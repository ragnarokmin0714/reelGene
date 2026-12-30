//! The fallback for links no resolver claims: the user's own yt-dlp, asked
//! only for facts (`-J`). reelgene still downloads with its own engine, so
//! resume, the local-network guard and the DRM refusal all apply as usual.
//!
//! It never claims a link by itself (`matches` is false): the clipboard
//! watcher would otherwise hand every web page copied to an external
//! program. The engine turns to it only for a link the user added that no
//! other resolver claims, and only when yt-dlp was found.
//!
//! yt-dlp runs by absolute path with an argument array, the link after `--`
//! so it can never be read as an option, and `--ignore-config` so a config
//! file cannot add downloads, commands or output of its own. Before every
//! run it is checked against yt-dlp's signed releases (`tools.rs`).

use super::{
    Apart, Ctx, Discovered, EpisodeRef, Grade, ItemKind, MediaFile, MediaKind, Offer, Resolved,
    Resolver, Whole,
};
use crate::cookies;
use crate::error::{Error, Result};
use crate::failure::FailureKind;
use crate::hls::{AudioRendition, InitSection, Master, MediaPlaylist, Segment, Variant};
use crate::http::{Http, Proxy};
use crate::net;
use crate::tools::YtDlpTool;
use async_trait::async_trait;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use url::Url;

pub const ID: &str = "yt-dlp";

/// Long playlists take a while to list.
const TIMEOUT: Duration = Duration::from_secs(120);
/// A very long playlist's JSON is a few MB; anything far past that is not.
const MAX_OUTPUT: usize = 64 << 20;
/// One file with both picture and sound, as a plain download or HLS; else
/// any HLS video, for its master playlist (`master`): that lists the sound as
/// audio renditions, which the engine fetches and joins like any other's.
/// The rest only keeps yt-dlp from failing: files for picture and sound each
/// are read from its list of all formats (`apart`), whatever it picked.
const FORMAT: &str =
    "b[protocol=https]/b[protocol=http]/b[protocol*=m3u8]/bv*[protocol*=m3u8]/bv*+ba/b*";

pub struct YtDlp {
    tool: YtDlpTool,
}

impl YtDlp {
    /// Registered whether or not yt-dlp is there, so it can be fetched while
    /// reelgene runs, and jobs queued with it say what is missing.
    pub fn new(tool: YtDlpTool) -> Self {
        Self { tool }
    }

    /// What yt-dlp says of a link, and the link it said it of: the one given,
    /// or that without its language. yt-dlp knows sites by how their links
    /// look, and a language in one (`/zh-Hant/watch/1`) hides a site it does
    /// know. Such a link is asked about once more without, and that answer
    /// taken only from an extractor made for the site: another page may well
    /// be at the shorter address.
    async fn facts(&self, args: &[&str], url: &Url, cx: Ctx<'_>) -> Result<(Url, Value)> {
        let first = self.run(args, url, cx.http, cx.cancel).await;
        let unknown = match &first {
            Ok(info) => by_guess(info),
            Err(e) => e.kind() == FailureKind::NoVideo,
        };
        if unknown && let Some(plain) = without_language(url) {
            log::info!(
                "yt-dlp does not know {}; trying it without its language",
                net::redact(url)
            );
            match self.run(args, &plain, cx.http, cx.cancel).await {
                Ok(info) if !by_guess(&info) => return Ok((plain, info)),
                Err(e @ (Error::Drm(_) | Error::Cancelled)) => return Err(e),
                // It knows the site, then: this says more than the first.
                Err(e) if matches!(e.kind(), FailureKind::SignIn | FailureKind::CookiesRefused) => {
                    return Err(e);
                }
                _ => {}
            }
        }
        let info = first?;
        if is_a_page(&info) {
            return Err(Error::Explained(
                FailureKind::NoVideo,
                "yt-dlp found only a web page with a player, not its video".into(),
            ));
        }
        Ok((url.clone(), info))
    }

    /// Without cookies first; with them only when yt-dlp says the video
    /// needs signing in, and cookies were imported (`cookies.rs`).
    async fn run(
        &self,
        args: &[&str],
        url: &Url,
        http: &Http,
        cancel: &CancellationToken,
    ) -> Result<Value> {
        let path = &self.tool.ready(http, cancel).await?;
        let why = match self
            .run_once(path, args, url, None, http.proxy(), cancel)
            .await?
        {
            Ok(info) => return Ok(info),
            Err(Failed::Other(e)) => return Err(e),
            Err(Failed::SignIn(why)) => why,
        };
        let Some(jar) = self.tool.config().cookies.filter(|j| j.has()) else {
            return Err(Error::Explained(
                FailureKind::SignIn,
                format!(
                    "{why} (this video needs signing in: import a cookies.txt in \
                     Settings → Tools, or with `reelgene cookies import`)"
                ),
            ));
        };
        let lent = {
            let jar = jar.clone();
            tokio::task::spawn_blocking(move || jar.lend())
                .await
                .map_err(|e| Error::Invalid(format!("lending the cookies stopped: {e}")))??
        };
        log::info!("yt-dlp asked to sign in; trying again with the imported cookies");
        let outcome = self
            .run_once(path, args, url, Some(lent.path()), http.proxy(), cancel)
            .await;
        let back = jar.clone();
        let _ = tokio::task::spawn_blocking(move || back.give_back(lent, cookies::now())).await;
        match outcome? {
            Ok(info) => Ok(info),
            Err(Failed::Other(e)) => Err(e),
            Err(Failed::SignIn(why)) => Err(Error::Explained(
                FailureKind::CookiesRefused,
                format!(
                    "{why} (asked to sign in even with the imported cookies: they may have \
                     expired or be for another account; export and import them again)"
                ),
            )),
        }
    }

    /// One run of yt-dlp. The outer error stops everything (cancelled, cannot
    /// start); the inner one is what yt-dlp itself said.
    async fn run_once(
        &self,
        path: &Path,
        args: &[&str],
        url: &Url,
        cookies: Option<&Path>,
        proxy: &Proxy,
        cancel: &CancellationToken,
    ) -> Result<std::result::Result<Value, Failed>> {
        let mut cmd = crate::mux::command(path);
        cmd.args(["--ignore-config", "--no-warnings", "--no-progress", "-J"])
            .args(args);
        if let Some(file) = cookies {
            cmd.arg("--cookies").arg(file);
        }
        go_through(&mut cmd, proxy);
        cmd.arg("--")
            .arg(url.as_str())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = cmd.spawn().map_err(|e| Error::io(path, e))?;
        // Dropping the future kills yt-dlp (`kill_on_drop`).
        let out = tokio::select! {
            _ = cancel.cancelled() => return Err(Error::Cancelled),
            out = tokio::time::timeout(TIMEOUT, child.wait_with_output()) => out
                .map_err(|_| {
                    Error::Explained(FailureKind::YtDlp, "yt-dlp did not answer in time".into())
                })?
                .map_err(|e| Error::io(path, e))?,
        };
        if !out.status.success() {
            let why = last_error(&out.stderr);
            if why.contains("DRM") {
                return Ok(Err(Failed::Other(Error::Drm("reported by yt-dlp".into()))));
            }
            if asks_to_sign_in(&out.stderr) {
                return Ok(Err(Failed::SignIn(why)));
            }
            let kind = if why.contains("Requested format is not available") {
                FailureKind::OtherFormat
            } else if why.contains("Unsupported URL") {
                FailureKind::NoVideo
            } else {
                FailureKind::YtDlp
            };
            return Ok(Err(Failed::Other(Error::Explained(
                kind,
                format!("yt-dlp: {why}"),
            ))));
        }
        if out.stdout.len() > MAX_OUTPUT {
            return Err(Error::TooLarge("yt-dlp's answer".into()));
        }
        Ok(serde_json::from_slice(&out.stdout).map_err(|e| {
            Failed::Other(Error::Explained(
                FailureKind::YtDlp,
                format!("yt-dlp gave an answer that is not JSON: {e}"),
            ))
        }))
    }
}

/// Send yt-dlp out the way reelgene goes itself: asked directly, the site
/// saw the address a proxy was set to hide, and links it bound to that
/// address were refused to the download, which does use the proxy. Given in
/// the environment, which only this user can read, not as an argument, which
/// everyone on the machine can: it may hold a password.
fn go_through(cmd: &mut tokio::process::Command, proxy: &Proxy) {
    match proxy {
        // yt-dlp finds the system's by itself, as reelgene's client does.
        Proxy::System => {}
        Proxy::Direct => {
            cmd.args(["--proxy", ""]);
        }
        Proxy::Via(url) => {
            for name in ["http_proxy", "https_proxy", "all_proxy"] {
                cmd.env_remove(name.to_uppercase()).env(name, url.as_str());
            }
            // Exceptions are the system proxy's, which this one replaces.
            cmd.env_remove("NO_PROXY").env_remove("no_proxy");
        }
    }
}

enum Failed {
    /// yt-dlp's reason; cookies may help.
    SignIn(String),
    Other(Error),
}

/// yt-dlp's own words when a site wants someone signed in: its hint names
/// its `--cookies` options, and sites' age and account checks say "sign in".
/// Read from all of stderr: `last_error` shortens the line.
fn asks_to_sign_in(stderr: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stderr).to_lowercase();
    text.lines().filter(|l| l.starts_with("error:")).any(|l| {
        [
            "--cookies",
            "sign in to confirm",
            "login required",
            "registered users",
            "members-only",
        ]
        .iter()
        .any(|w| l.contains(w))
    })
}

#[async_trait]
impl Resolver for YtDlp {
    fn id(&self) -> &'static str {
        ID
    }

    fn matches(&self, _: &Url) -> bool {
        false
    }

    async fn discover(&self, url: &Url, cx: Ctx<'_>) -> Result<Discovered> {
        let (url, info) = self.facts(&["--flat-playlist"], url, cx).await?;
        let title = text(&info, "title").unwrap_or("video").to_owned();
        let episodes = if info["_type"] == "playlist" {
            info["entries"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| {
                    // Flat entries carry a link, or for some sites only an id.
                    let link = [text(e, "url"), text(e, "webpage_url")]
                        .into_iter()
                        .flatten()
                        .find_map(web_link)?;
                    Some((link, text(e, "title").map(str::to_owned)))
                })
                .enumerate()
                .map(|(i, (link, name))| EpisodeRef {
                    index: i as i64 + 1,
                    title: name.unwrap_or_else(|| format!("{title} #{}", i + 1)),
                    hint: json!({ "url": link.as_str() }),
                    kind: ItemKind::Video,
                })
                .collect()
        } else if let Some(ep) = super::title::split_episode(&title) {
            // One episode of a series: file it under the series, by its number.
            let episodes = vec![EpisodeRef {
                index: ep.index,
                title: ep.label,
                hint: json!({}),
                kind: ItemKind::Video,
            }];
            return Ok(Discovered {
                title: ep.series,
                spec: json!({ "url": url.as_str() }),
                episodes,
            });
        } else {
            vec![EpisodeRef {
                index: 1,
                title: title.clone(),
                hint: json!({}),
                kind: ItemKind::Video,
            }]
        };
        Ok(Discovered {
            title,
            spec: json!({ "url": url.as_str() }),
            episodes,
        })
    }

    async fn resolve(&self, spec: &Value, hint: &Value, cx: Ctx<'_>) -> Result<Resolved> {
        self.offer(spec, hint, cx)
            .await?
            .whole
            .map(|w| w.from)
            .ok_or_else(nothing_usable)
    }

    async fn offer(&self, spec: &Value, hint: &Value, cx: Ctx<'_>) -> Result<Offer> {
        let page = [text(hint, "url"), text(spec, "url")]
            .into_iter()
            .flatten()
            .find_map(web_link)
            .ok_or_else(|| Error::resolver(ID, "the stored link is unreadable"))?;
        let (_, info) = self
            .facts(&["--no-playlist", "-f", FORMAT], &page, cx)
            .await?;
        read_offer(&info).ok_or_else(nothing_usable)
    }
}

/// Whether yt-dlp had no extractor for the site and looked through the page
/// as it would any other.
fn by_guess(info: &Value) -> bool {
    text(info, "extractor_key") == Some("Generic")
}

/// Whether the "video" is a web page. Pages name their embeddable player in
/// `og:video`, which yt-dlp, guessing, hands on as if it were a file.
fn is_a_page(info: &Value) -> bool {
    matches!(text(info, "ext"), Some("html" | "htm"))
}

/// Languages sites put first in their links. Left out are codes that are as
/// likely a word there (`id`, `is`, `my`, `no`, `so`, `to`).
const LANGUAGES: [&str; 27] = [
    "ar", "cs", "da", "de", "el", "en", "es", "fi", "fr", "he", "hi", "hu", "it", "ja", "ko", "ms",
    "nl", "pl", "pt", "ro", "ru", "sv", "th", "tr", "uk", "vi", "zh",
];

/// The link without the language its path starts with (`en`, `pt-BR`,
/// `zh-Hans`, `es-419`), if it does and goes on after it.
fn without_language(url: &Url) -> Option<Url> {
    let (first, rest) = url.path().strip_prefix('/')?.split_once('/')?;
    let mut parts = first.split(['-', '_']);
    let language = parts.next()?.to_ascii_lowercase();
    // A script or a region, or both.
    let tags: Vec<&str> = parts.collect();
    let is_tag =
        |t: &&str| (2..=4).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_alphanumeric());
    if !LANGUAGES.contains(&language.as_str())
        || tags.len() > 2
        || !tags.iter().all(is_tag)
        || rest.trim_matches('/').is_empty()
    {
        return None;
    }
    let mut plain = url.clone();
    plain.set_path(&format!("/{rest}"));
    Some(plain)
}

fn nothing_usable() -> Error {
    Error::Explained(
        FailureKind::OtherFormat,
        "yt-dlp found neither files nor an HLS or DASH video, only formats reelgene does not \
         download"
            .into(),
    )
}

/// What yt-dlp's answer for one video can be downloaded from.
fn read_offer(info: &Value) -> Option<Offer> {
    let whole = whole(info);
    let mut apart = apart(info);
    if let Some(w) = &whole {
        // Whole is simpler, and better at the same height.
        apart = apart.zip(w.grade.height).and_then(|(mut a, h)| {
            a.pictures
                .retain(|p| p.grade.height.is_some_and(|ph| ph > h));
            (!a.pictures.is_empty()).then_some(a)
        });
    }
    (whole.is_some() || apart.is_some()).then_some(Offer { whole, apart })
}

/// The format yt-dlp picked, when it is one: a file, an HLS playlist, or DASH
/// pieces (picture alone, or with the sound in them).
fn whole(info: &Value) -> Option<Whole> {
    if info["requested_formats"].is_array() {
        return None;
    }
    let mut in_pieces = None;
    let (kind, link) = match text(info, "protocol").unwrap_or_default() {
        // The master playlist, so the engine picks the quality itself.
        p if p.contains("m3u8") => {
            let link = text(info, "manifest_url").or_else(|| text(info, "url"));
            (MediaKind::Hls, link)
        }
        "http" | "https" | "" => (MediaKind::File, text(info, "url")),
        PIECES if info["is_live"] != true => {
            in_pieces = Some(pieces(info)?);
            (MediaKind::Hls, listed_at(info))
        }
        _ => return None,
    };
    Some(Whole {
        from: Resolved {
            url: link.and_then(web_link)?,
            kind,
            headers: headers(info),
        },
        grade: grade(info, info, in_pieces.as_ref()),
        chunk: chunk(info),
        master: (kind == MediaKind::Hls && in_pieces.is_none())
            .then(|| master(info))
            .flatten(),
        pieces: in_pieces,
    })
}

/// The master playlist the picked format is from, as yt-dlp read it. Some
/// sites give it to yt-dlp and refuse it to reelgene, or do so now and then,
/// but not the playlists it names; and yt-dlp does not ask for it again
/// either. `None` where its list leaves something to guess: the engine then
/// asks for the master itself.
fn master(info: &Value) -> Option<Master> {
    const SOUND: &str = "sound";
    let from = text(info, "manifest_url")?;
    let (mut variants, mut sounds, mut unsure) = (Vec::new(), Vec::new(), false);
    for f in info["formats"].as_array()? {
        let hls = text(f, "protocol").is_some_and(|p| p.contains("m3u8"));
        if !hls || text(f, "manifest_url") != Some(from) {
            continue;
        }
        // What is read there says which DRM it is.
        if f["has_drm"] == true {
            return None;
        }
        let url = text(f, "url").and_then(web_link)?;
        let silent = match (text(f, "vcodec"), text(f, "acodec")) {
            (Some("none"), Some("none")) => continue,
            // It often cannot tell the codec of a sound by itself.
            (Some("none"), _) => {
                sounds.push(f);
                continue;
            }
            (_, sound) => {
                unsure |= sound.is_none();
                sound == Some("none")
            }
        };
        // Rounded: `tbr` is the master's own figure over a thousand, and
        // what is on the disk is known by it.
        let bandwidth = f["tbr"].as_f64().map(|k| (k * 1000.0).round() as u64);
        variants.push(Variant {
            // A single playlist, not a master.
            url: Some(url).filter(|u| u.as_str() != from)?,
            bandwidth: bandwidth.filter(|b| *b > 0)?,
            average_bandwidth: None,
            height: height(f),
            codecs: text(f, "vcodec").map(str::to_owned),
            audio_group: silent.then(|| SOUND.to_owned()),
        });
    }
    // Whether those have sound of their own is a guess with some beside them.
    if unsure && !sounds.is_empty() {
        return None;
    }
    let audio = match sounds.as_slice() {
        [] => Vec::new(),
        [first, rest @ ..] => {
            // In several languages, only the master says which is the usual.
            if rest.iter().any(|s| voice(s) != voice(first)) {
                return None;
            }
            let url = text(sound(&sounds)?, "url").and_then(web_link)?;
            vec![AudioRendition {
                group: SOUND.to_owned(),
                name: SOUND.to_owned(),
                language: text(first, "language").map(str::to_owned),
                default: true,
                url: Some(url),
            }]
        }
    };
    (!variants.is_empty()).then_some(Master { variants, audio })
}

/// Which sound it is, whatever its quality: its language and its name in the
/// playlist, which yt-dlp follows with the quality (`Main, high`).
fn voice(sound: &Value) -> (Option<&str>, Option<&str>) {
    let note = text(sound, "format_note");
    (
        text(sound, "language"),
        note.map(|n| n.split_once(", ").map_or(n, |(name, _)| name)),
    )
}

/// yt-dlp's name for a format that comes in pieces (DASH).
const PIECES: &str = "http_dash_segments";

/// Picture and sound apart: as a file each, which is simpler, or in pieces
/// where only those have the taller picture.
fn apart(info: &Value) -> Option<Apart> {
    // Never ends: there is no whole file to fetch.
    if info["is_live"] == true {
        return None;
    }
    let files = of_protocols(info, &["http", "https"]);
    let pieces = of_protocols(info, &[PIECES]);
    let tallest = |a: &Apart| a.pictures.iter().filter_map(|p| p.grade.height).max();
    match (files, pieces) {
        (Some(f), Some(p)) if tallest(&p) > tallest(&f) => Some(p),
        (Some(f), _) => Some(f),
        (None, p) => p,
    }
}

/// The formats that hold only picture or only sound: every height's picture
/// that plays in the most places, and the sound to go with it.
fn of_protocols(info: &Value, protocols: &[&str]) -> Option<Apart> {
    let formats = info["formats"].as_array()?;
    // yt-dlp lists them worst first.
    let files = formats.iter().filter(|f| {
        text(f, "protocol").is_some_and(|p| protocols.contains(&p)) && f["has_drm"] != true
    });
    let codec = |f: &Value, key| text(f, key).unwrap_or("none").to_owned();
    let (mut pictures, mut sounds) = (BTreeMap::<Option<u32>, &Value>::new(), Vec::new());
    for f in files {
        match (codec(f, "vcodec").as_str(), codec(f, "acodec").as_str()) {
            ("none", "none") => {}
            ("none", _) => sounds.push(f),
            (_, "none") => {
                let best = pictures.entry(height(f)).or_insert(f);
                if plays(f) >= plays(best) {
                    *best = f;
                }
            }
            _ => {}
        }
    }
    // One without a height cannot be compared with those that have one.
    if pictures.len() > 1 {
        pictures.remove(&None);
    }
    let pictures: Vec<_> = pictures.values().filter_map(|f| file(f, info)).collect();
    let sound = file(sound(&sounds)?, info)?;
    (!pictures.is_empty()).then_some(Apart { pictures, sound })
}

/// How sure a picture is to play on the user's machine; then how rich it is.
/// H.264 plays everywhere. Windows brings no HEVC decoder, and shows HDR
/// washed out on an ordinary screen.
fn plays(format: &Value) -> (bool, u8, u64) {
    let sdr = text(format, "dynamic_range").is_none_or(|r| r == "SDR");
    let codec = text(format, "vcodec").unwrap_or_default();
    let known = [
        ("avc", 4),
        ("h264", 4),
        ("vp9", 3),
        ("vp09", 3),
        ("av01", 2),
        ("hvc", 1),
        ("hev", 1),
        ("h265", 1),
    ];
    let rank = known.iter().find(|(name, _)| codec.starts_with(name));
    (sdr, rank.map_or(0, |(_, r)| *r), bitrate(format))
}

/// The sound yt-dlp ranks best (the original language, the fullest), as AAC
/// where that is offered in the same language and is not much poorer: it
/// plays in every MP4 player, which Opus and FLAC do not.
fn sound<'a>(sounds: &[&'a Value]) -> Option<&'a Value> {
    let best = *sounds.last()?;
    let enough = (bitrate(best) / 2).min(96_000);
    let aac = sounds.iter().rev().find(|f| {
        let codec = text(f, "acodec").unwrap_or_default();
        (codec.starts_with("mp4a") || codec.starts_with("aac"))
            && f["language"] == best["language"]
            && f["language_preference"] == best["language_preference"]
            && bitrate(f) >= enough
    });
    Some(aac.copied().unwrap_or(best))
}

fn file(format: &Value, info: &Value) -> Option<MediaFile> {
    let exact = format["filesize"].as_u64().unwrap_or(0);
    let (link, pieces) = match text(format, "protocol") {
        Some(PIECES) => (listed_at(format), Some(pieces(format)?)),
        _ => (text(format, "url"), None),
    };
    Some(MediaFile {
        url: link.and_then(web_link)?,
        headers: headers(format),
        id: format!("{}/{exact}", text(format, "format_id").unwrap_or_default()),
        ext: text(format, "ext").unwrap_or_default().to_owned(),
        grade: grade(format, info, pieces.as_ref()),
        chunk: chunk(format),
        pieces,
    })
}

/// Where pieces were listed: the manifest.
fn listed_at(format: &Value) -> Option<&str> {
    text(format, "manifest_url").or_else(|| text(format, "url"))
}

/// A format's pieces as the playlist they would be in HLS. yt-dlp lists the
/// init section among them, as the one with no duration, first in every
/// period; an extractor that gives no durations at all has it first.
fn pieces(format: &Value) -> Option<MediaPlaylist> {
    let listed = format["fragments"].as_array()?;
    let base = [text(format, "fragment_base_url"), text(format, "url")]
        .into_iter()
        .flatten()
        .find_map(web_link);
    let timed = listed.iter().any(|f| f["duration"].is_number());
    let mut list = MediaPlaylist {
        is_vod: true,
        ..Default::default()
    };
    let (mut init, mut again, mut seen) = (None, false, HashSet::new());
    for (i, piece) in listed.iter().enumerate() {
        let link = text(piece, "url").or_else(|| text(piece, "path"))?;
        let url = match web_link(link) {
            Some(url) => url,
            None => base.as_ref()?.join(link).ok()?,
        };
        let duration = piece["duration"].as_f64();
        if (timed && duration.is_none()) || (!timed && i == 0) {
            let section = InitSection {
                url,
                byterange: None,
                key: None,
            };
            let known = list.inits.iter().position(|i| *i == section);
            init = Some(known.unwrap_or_else(|| {
                list.inits.push(section);
                list.inits.len() - 1
            }));
            again = !list.segments.is_empty();
            continue;
        }
        // One address twice is a file cut by byte ranges, which yt-dlp does
        // not pass on: each piece would be all of it.
        if !seen.insert(url.clone()) {
            return None;
        }
        list.segments.push(Segment {
            seq: i as u64,
            url,
            duration: duration.unwrap_or(0.0),
            byterange: None,
            key: None,
            // Without one there is no telling what the pieces are.
            init: Some(init?),
            discontinuity: std::mem::take(&mut again),
        });
    }
    (!list.segments.is_empty()).then_some(list)
}

/// How much to ask for at a time, where yt-dlp knows a CDN to slow down
/// requests for more.
fn chunk(format: &Value) -> Option<u64> {
    let bytes = format["downloader_options"]["http_chunk_size"].as_u64()?;
    // A wrong number must not turn a film into a million requests.
    Some(bytes.max(1 << 20))
}

fn height(format: &Value) -> Option<u32> {
    format["height"].as_u64().and_then(|h| h.try_into().ok())
}

/// Its size is the site's own figure, else yt-dlp's estimate, else reckoned.
fn grade(format: &Value, info: &Value, pieces: Option<&MediaPlaylist>) -> Grade {
    let bitrate = bitrate(format);
    let size = [&format["filesize"], &format["filesize_approx"]]
        .into_iter()
        .find_map(Value::as_u64)
        .or_else(|| {
            let secs = info["duration"].as_f64();
            let secs = secs.or_else(|| pieces.map(MediaPlaylist::duration))?;
            (bitrate > 0).then_some((bitrate as f64 * secs / 8.0) as u64)
        });
    Grade {
        height: height(format),
        bitrate,
        size,
    }
}

/// yt-dlp counts in thousands of bits a second, with fractions.
fn bitrate(format: &Value) -> u64 {
    format["tbr"].as_f64().map_or(0, |k| (k * 1000.0) as u64)
}

fn headers(format: &Value) -> Vec<(String, String)> {
    format["http_headers"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
        .collect()
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)?.as_str()
}

fn web_link(s: &str) -> Option<Url> {
    Url::parse(s)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https"))
}

/// yt-dlp's own reason, from its last `ERROR:` line, with links redacted:
/// they may carry signatures.
fn last_error(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .rev()
        .find(|l| l.starts_with("ERROR:"))
        .or_else(|| text.lines().rev().find(|l| !l.trim().is_empty()))
        .unwrap_or("yt-dlp failed without saying why");
    let line = line.trim_start_matches("ERROR:").trim();
    let redacted: Vec<String> = line
        .split(' ')
        .map(|w| match web_link(w) {
            Some(u) => net::redact(&u),
            // "abc123:" parses as a URL too; only web links carry secrets.
            None => w.to_owned(),
        })
        .collect();
    let mut out = redacted.join(" ");
    if out.len() > 300 {
        let cut = (0..=300)
            .rev()
            .find(|i| out.is_char_boundary(*i))
            .unwrap_or(0);
        out.truncate(cut);
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn its_reason_is_kept_and_signed_links_in_it_are_not() {
        let stderr = b"WARNING: something\nERROR: [generic] Unable to download https://cdn.example/v.mp4?sig=SECRET: HTTP Error 403\n";
        let why = last_error(stderr);
        assert!(why.starts_with("[generic] Unable to download"), "{why}");
        assert!(!why.contains("SECRET"), "{why}");
        let why = last_error(b"ERROR: [x] AbC123: Requested format is not available\n");
        assert_eq!(why, "[x] AbC123: Requested format is not available");
    }

    #[test]
    fn a_language_is_taken_off_a_link_and_nothing_else_is() {
        let plain = |path: &str| {
            let url = Url::parse(&format!("https://site.example{path}")).unwrap();
            without_language(&url).map(|u| u[url::Position::BeforePath..].to_owned())
        };
        for tag in [
            "en",
            "zh-Hans",
            "zh-hant-tw",
            "pt-BR",
            "pt_br",
            "es-419",
            "JA",
        ] {
            assert_eq!(
                plain(&format!("/{tag}/watch/a%2Fb/?p=2#t")).as_deref(),
                Some("/watch/a%2Fb/?p=2#t"),
                "{tag}"
            );
        }
        for path in [
            "/watch/1",
            "/en",
            "/en/",
            "/en//",
            "/",
            "/tv/1",
            "/my-list/1",
            "/my/1",
            "/english/1",
            "/en-something/1",
            "/en-/1",
            "/watch/en/1",
            "/de-a-b-c/1",
            "/fr-été/1",
        ] {
            assert_eq!(plain(path), None, "{path}");
        }
    }

    #[test]
    fn a_site_asking_to_sign_in_is_told_apart() {
        let hint = b"ERROR: [x] abc: Sign in to confirm your age. This video may be inappropriate for some users. Use --cookies-from-browser or --cookies for the authentication.\n";
        assert!(asks_to_sign_in(hint));
        assert!(asks_to_sign_in(
            b"ERROR: [x] abc: This video is only available for registered users\n"
        ));
        assert!(!asks_to_sign_in(b"ERROR: [x] abc: Video unavailable\n"));
        assert!(
            !asks_to_sign_in(b"WARNING: --cookies is deprecated\nERROR: [x] HTTP Error 404\n"),
            "only what made it fail counts"
        );
    }

    /// A format as yt-dlp lists it, with what `more` adds.
    fn format(id: &str, vcodec: &str, acodec: &str, tbr: f64, more: Value) -> Value {
        let mut f = json!({
            "format_id": id,
            "protocol": "https",
            "url": format!("https://cdn.example/{id}"),
            "vcodec": vcodec,
            "acodec": acodec,
            "tbr": tbr,
            "ext": if vcodec == "none" { "m4a" } else { "mp4" },
            "http_headers": { "Referer": "https://site.example/" },
            "downloader_options": { "http_chunk_size": 10_485_760 },
        });
        let more = more.as_object().unwrap().clone();
        f.as_object_mut().unwrap().extend(more);
        f
    }

    fn picture(id: &str, codec: &str, height: u32, tbr: f64) -> Value {
        format(id, codec, "none", tbr, json!({ "height": height }))
    }

    /// yt-dlp's answer when it picked two files.
    fn two_files(formats: Vec<Value>) -> Value {
        json!({ "requested_formats": [{}, {}], "duration": 100.0, "formats": formats })
    }

    #[test]
    fn files_for_picture_and_sound_are_read_from_its_list() {
        let mut storyboard = format("sb", "none", "none", 0.0, json!({ "height": 90 }));
        storyboard["protocol"] = "mhtml".into();
        let mut pieces = picture("pieces", "avc1.640028", 2160, 9000.0);
        pieces["protocol"] = "http_dash_segments".into();
        let mut locked = picture("locked", "avc1.640028", 1440, 6000.0);
        locked["has_drm"] = true.into();
        let mut hdr = picture("1080-hdr", "avc1.640028", 1080, 9000.0);
        hdr["dynamic_range"] = "HDR10".into();
        let info = two_files(vec![
            storyboard,
            format("a-low", "none", "mp4a.40.5", 48.0, json!({})),
            format(
                "a-aac",
                "none",
                "mp4a.40.2",
                128.0,
                json!({ "filesize": 1_600_000 }),
            ),
            format("a-opus", "none", "opus", 160.0, json!({})),
            picture("360", "avc1.4d401e", 360, 400.0),
            picture("1080-avc", "avc1.640028", 1080, 3000.0),
            picture("1080-hevc", "hvc1.1.6", 1080, 1500.0),
            picture("1080-av1", "av01.0.08M.08", 1080, 4000.0),
            hdr,
            locked,
            pieces,
        ]);
        let offer = read_offer(&info).unwrap();
        assert!(offer.whole.is_none());
        let apart = offer.apart.unwrap();
        let ids: Vec<_> = apart.pictures.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["360/0", "1080-avc/0"], "one a height, playable first");
        let best = &apart.pictures[1];
        assert_eq!(best.grade.bitrate, 3_000_000);
        assert_eq!(best.grade.size, Some(37_500_000), "from 100 s of it");
        assert_eq!(best.chunk, Some(10_485_760));
        assert_eq!(
            best.headers,
            [("Referer".into(), "https://site.example/".into())]
        );
        assert_eq!(
            apart.sound.id, "a-aac/1600000",
            "AAC, though Opus is richer"
        );
        assert_eq!(apart.sound.ext, "m4a");
    }

    #[test]
    fn the_sound_is_the_original_language_and_not_a_poor_one() {
        let pick = |sounds: Vec<Value>| {
            let mut formats = sounds;
            formats.push(picture("p", "avc1", 720, 1000.0));
            let offer = read_offer(&two_files(formats)).unwrap();
            offer.apart.unwrap().sound.id
        };
        let lang = |l: &str, pref: i32| json!({ "language": l, "language_preference": pref });
        // yt-dlp puts the original last.
        let dubbed = format("dubbed", "none", "mp4a.40.2", 128.0, lang("en", -1));
        let original = format("original", "none", "opus", 128.0, lang("ja", 10));
        assert_eq!(pick(vec![dubbed, original]), "original/0");
        let poor = format("poor", "none", "mp4a.40.5", 32.0, json!({}));
        let good = format("good", "none", "opus", 160.0, json!({}));
        assert_eq!(pick(vec![poor, good.clone()]), "good/0");
        let fine = format("fine", "none", "mp4a.40.2", 192.0, json!({}));
        let lossless = format("lossless", "none", "flac", 1400.0, json!({}));
        assert_eq!(pick(vec![good, fine, lossless]), "fine/0");
    }

    #[test]
    fn files_apart_are_offered_beside_a_whole_one_only_when_taller() {
        let answer = |height: u32, protocol: &str| {
            let mut info = two_files(vec![
                format("a", "none", "mp4a.40.2", 128.0, json!({})),
                picture("720", "avc1", 720, 1000.0),
                picture("1080", "avc1", 1080, 3000.0),
            ]);
            let picked = info.as_object_mut().unwrap();
            picked.remove("requested_formats");
            let one = format("whole", "avc1", "mp4a", 500.0, json!({ "height": height }));
            picked.extend(one.as_object().unwrap().clone());
            info["protocol"] = protocol.into();
            info["manifest_url"] = "https://cdn.example/master.m3u8".into();
            read_offer(&info).unwrap()
        };
        let heights = |o: &Offer| {
            let apart = o.apart.as_ref();
            apart.map(|a| a.pictures.iter().filter_map(|p| p.grade.height).collect())
        };
        let low = answer(360, "https");
        assert_eq!(heights(&low), Some(vec![720, 1080]));
        let whole = low.whole.unwrap();
        assert_eq!(whole.from.kind, MediaKind::File);
        assert_eq!(whole.chunk, Some(10_485_760), "slowed down as well");
        assert_eq!(heights(&answer(720, "https")), Some(vec![1080]));
        let hls = answer(1080, "m3u8_native");
        assert_eq!(heights(&hls), None, "HLS has it already");
        let whole = hls.whole.unwrap().from;
        assert_eq!(whole.kind, MediaKind::Hls);
        assert_eq!(whole.url.path(), "/master.m3u8");
    }

    /// As yt-dlp 2026.12 lists one from a manifest: paths and an init section
    /// without a duration.
    fn in_pieces(mut format: Value, pieces: Value) -> Value {
        let id = format["format_id"].as_str().unwrap().to_owned();
        let more = json!({
            "protocol": "http_dash_segments",
            "url": "https://site.example/v/manifest.mpd?sig=1",
            "manifest_url": "https://site.example/v/manifest.mpd?sig=1",
            "fragment_base_url": format!("https://cdn.example/v/{id}/"),
            "fragments": pieces,
        });
        let more = more.as_object().unwrap().clone();
        format.as_object_mut().unwrap().extend(more);
        format
    }

    fn some_pieces() -> Value {
        json!([
            { "path": "init.mp4" },
            { "path": "1.m4s", "duration": 40.0 },
            { "path": "2.m4s", "duration": 20.0 },
        ])
    }

    #[test]
    fn pieces_are_read_as_a_playlist_would_be() {
        let mut info = two_files(vec![
            in_pieces(
                format("a", "none", "mp4a.40.2", 128.0, json!({})),
                some_pieces(),
            ),
            in_pieces(picture("720", "avc1", 720, 1000.0), some_pieces()),
        ]);
        info["duration"] = Value::Null;
        let apart = read_offer(&info).unwrap().apart.unwrap();
        let picture = &apart.pictures[0];
        assert_eq!(picture.url.path(), "/v/manifest.mpd");
        assert_eq!(picture.grade.size, Some(7_500_000), "from 60 s of pieces");
        let list = picture.pieces.as_ref().unwrap();
        assert!(list.is_vod);
        assert_eq!(list.inits.len(), 1);
        assert_eq!(
            list.inits[0].url.as_str(),
            "https://cdn.example/v/720/init.mp4"
        );
        let got: Vec<_> = list
            .segments
            .iter()
            .map(|s| (s.seq, s.url.path(), s.duration, s.init))
            .collect();
        assert_eq!(
            got,
            [
                (1, "/v/720/1.m4s", 40.0, Some(0)),
                (2, "/v/720/2.m4s", 20.0, Some(0))
            ]
        );
        assert!(apart.sound.pieces.is_some());
    }

    #[test]
    fn a_new_period_brings_its_own_init_section() {
        let list = |given: Value| pieces(&in_pieces(picture("p", "avc1", 720, 1.0), given));
        let two = list(json!([
            { "path": "ad/init" }, { "path": "ad/1", "duration": 5.0 },
            { "url": "https://other.example/init" },
            { "url": "https://other.example/1", "duration": 5.0 },
            { "url": "https://other.example/2", "duration": 5.0 },
        ]));
        let two = two.unwrap();
        assert_eq!(two.inits.len(), 2);
        let marks: Vec<_> = two
            .segments
            .iter()
            .map(|s| (s.init, s.discontinuity))
            .collect();
        assert_eq!(marks, [(Some(0), false), (Some(1), true), (Some(1), false)]);
        // Without durations, only the first can be the init section.
        let untimed = list(json!([{ "path": "i" }, { "path": "1" }, { "path": "2" }]));
        assert_eq!(untimed.unwrap().segments.len(), 2);
        // Not to be pieced together: byte ranges of one file, no init, none.
        for wrong in [
            json!([{ "path": "i" }, { "path": "f", "duration": 4.0 }, { "path": "f", "duration": 4.0 }]),
            json!([{ "path": "1", "duration": 4.0 }, { "path": "2", "duration": 4.0 }]),
            json!([{ "path": "i" }]),
            json!([]),
        ] {
            assert!(list(wrong.clone()).is_none(), "{wrong}");
        }
    }

    #[test]
    fn pieces_are_taken_for_a_taller_picture_than_the_files_have() {
        let sound = || format("a", "none", "mp4a.40.2", 128.0, json!({}));
        let offer = |piece_height: u32| {
            let taller = picture("pieces", "avc1", piece_height, 9000.0);
            read_offer(&two_files(vec![
                sound(),
                in_pieces(sound(), some_pieces()),
                picture("file", "avc1", 1080, 3000.0),
                in_pieces(taller, some_pieces()),
            ]))
        };
        let in_pieces_at = |height: u32| {
            let apart = offer(height).unwrap().apart.unwrap();
            let all = apart.pictures.iter().chain([&apart.sound]);
            all.map(|f| f.pieces.is_some()).collect::<Vec<_>>()
        };
        assert_eq!(in_pieces_at(2160), [true, true], "both, never mixed");
        assert_eq!(in_pieces_at(1080), [false, false], "files are simpler");
    }

    #[test]
    fn a_video_without_sound_may_come_in_pieces_too() {
        let mut silent = in_pieces(picture("p", "avc1", 720, 1000.0), some_pieces());
        silent["formats"] = json!([silent.clone()]);
        let offer = read_offer(&silent).unwrap();
        assert!(offer.apart.is_none());
        let whole = offer.whole.unwrap();
        assert_eq!(whole.pieces.unwrap().segments.len(), 2);
        assert_eq!(whole.grade.height, Some(720));
        silent["is_live"] = true.into();
        assert!(read_offer(&silent).is_none(), "a live one never ends");
    }

    #[test]
    fn a_video_in_no_form_reelgene_fetches_is_said_to_be_so() {
        let mut only = picture("p", "avc1", 720, 1000.0);
        only["protocol"] = "http_dash_segments".into();
        let sound = format("a", "none", "mp4a.40.2", 128.0, json!({}));
        assert!(read_offer(&two_files(vec![sound.clone(), only])).is_none());
        // One format that is a stream of another kind.
        let rtmp = json!({ "protocol": "rtmp", "url": "https://cdn.example/x" });
        assert!(read_offer(&rtmp).is_none());
        // A live one never ends.
        let mut live = two_files(vec![sound, picture("p", "avc1", 720, 1000.0)]);
        live["is_live"] = true.into();
        assert!(read_offer(&live).is_none());
        assert_eq!(nothing_usable().kind(), FailureKind::OtherFormat);
    }

    #[test]
    fn a_master_playlist_is_known_from_its_formats() {
        const FROM: &str = "https://cdn.example/master.m3u8";
        let hls = |id: &str, more: Value| {
            let mut f = json!({
                "format_id": id, "protocol": "m3u8_native", "has_drm": false,
                "url": format!("https://cdn.example/{id}.m3u8"), "manifest_url": FROM,
            });
            f.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            f
        };
        let picture = |id: &str, acodec: Value, tbr: f64| {
            let height = id.parse::<u32>().unwrap();
            let more =
                json!({ "vcodec": "avc1.64001f", "acodec": acodec, "tbr": tbr, "height": height });
            hls(id, more)
        };
        let sound = |id: &str, language: Value, note: &str| {
            let more = json!({
                "vcodec": "none", "acodec": null, "language": language, "format_note": note,
            });
            hls(id, more)
        };
        let read = |formats: &[Value]| {
            let mut info = formats.last().unwrap().clone();
            info["formats"] = json!(formats);
            master(&info)
        };
        let (low, high) = (
            sound("low", Value::Null, "Main, low"),
            sound("high", Value::Null, "Main, high"),
        );
        let silent = [
            picture("360", json!("none"), 460.56),
            picture("720", json!("none"), 2149.281),
        ];
        let with = |sounds: &[&Value]| {
            let sounds = sounds.iter().map(|s| (*s).clone());
            sounds.chain(silent.clone()).collect::<Vec<_>>()
        };

        let m = read(&with(&[&low, &high])).unwrap();
        let got: Vec<_> = m.variants.iter().map(|v| (v.height, v.bandwidth)).collect();
        assert_eq!(
            got,
            [(Some(360), 460_560), (Some(720), 2_149_281)],
            "as the master says it"
        );
        for v in &m.variants {
            let sound = crate::hls::audio_for(&m, v).unwrap().url.clone().unwrap();
            assert_eq!(sound.path(), "/high.m3u8", "the best of one sound");
        }

        // Sound in every picture: nothing to fetch beside.
        let whole = [
            picture("360", json!("mp4a.40.2"), 500.0),
            picture("720", Value::Null, 900.0),
        ];
        let m = read(&whole).unwrap();
        assert!(m.audio.is_empty() && m.variants.iter().all(|v| v.audio_group.is_none()));

        // Left for the master itself to say.
        let french = sound("fr", json!("fr"), "Main, high");
        assert!(
            read(&with(&[&low, &french])).is_none(),
            "which language is the usual"
        );
        let comments = sound("comments", Value::Null, "Commentary, high");
        assert!(
            read(&with(&[&low, &comments])).is_none(),
            "nor which of two sounds"
        );
        let mut unsure = with(&[&high]);
        unsure[1]["acodec"] = Value::Null;
        assert!(read(&unsure).is_none(), "whether a picture has sound");
        let mut locked = with(&[&high]);
        locked[1]["has_drm"] = true.into();
        assert!(read(&locked).is_none(), "which DRM");
        let mut unrated = with(&[&high]);
        unrated[1]["tbr"] = Value::Null;
        assert!(read(&unrated).is_none(), "how rich a picture is");
        let mut single = picture("720", json!("mp4a.40.2"), 900.0);
        single["url"] = FROM.into();
        assert!(read(&[single]).is_none(), "one playlist is no master");

        // Another master's formats are not its own.
        let mut other = picture("1080", json!("none"), 4000.0);
        other["manifest_url"] = "https://cdn.example/other.m3u8".into();
        let mut formats = vec![other];
        formats.extend(with(&[&high]));
        assert_eq!(read(&formats).unwrap().variants.len(), 2);
    }

    #[test]
    fn it_never_claims_a_link_by_itself() {
        let tool = crate::tools::YtDlpConfig::new(None, "/tools".into(), "/r.json".into());
        let r = YtDlp::new(YtDlpTool::new(tool));
        assert!(!r.matches(&Url::parse("https://site.example/watch/1").unwrap()));
    }
}
