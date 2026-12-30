//! End-to-end: the engine against a fake CDN on 127.0.0.1.
//!
//! These prove what the design exists for: an interrupted download — by an
//! error, a pause, an expired URL or the program closing — resumes by
//! fetching only what is missing, against a freshly resolved playlist, and the
//! result is byte-identical to an uninterrupted one.

mod support;

use cbc::cipher::{BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
use reelgene_core::Error;
use reelgene_core::crypto::iv_from_sequence;
use reelgene_core::engine::{
    Command, Engine, EngineConfig, EpisodeId, Event, Notice, Status, Target,
};
use reelgene_core::failure::FailureKind;
use reelgene_core::hls::{InitSection, MediaPlaylist, Quality, Segment};
use reelgene_core::http::HttpConfig;
use reelgene_core::paths::DEFAULT_TEMPLATE;
use reelgene_core::resolver::{
    Apart, Ctx, Discovered, EpisodeRef, Grade, ItemKind, MediaFile, MediaKind, Offer, Resolved,
    Resolver, Whole,
};
use reelgene_core::store::NewJob;
use reelgene_core::tools::{YtDlpConfig, YtDlpTool};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(unix)]
use support::signer::{Sig, TestKey};
use support::{FakeCdn, Fault};
use tokio::sync::broadcast;
use url::Url;

const KEY: [u8; 16] = [0x11; 16];
const SEGMENTS: u64 = 6;
const SEG_LEN: usize = 1024;

fn plaintext(seq: u64, salt: u64) -> Vec<u8> {
    (0..SEG_LEN)
        .map(|i| ((i as u64 * 7 + seq * 13 + salt) % 251) as u8)
        .collect()
}

/// No IV in the playlist: the IV is the sequence number, as real packagers do.
fn encrypt(seq: u64, plain: &[u8]) -> Vec<u8> {
    let mut buf = vec![0u8; plain.len() + 16];
    let n = cbc::Encryptor::<aes::Aes128>::new(&KEY.into(), &iv_from_sequence(seq).into())
        .encrypt_padded_b2b::<Pkcs7>(plain, &mut buf)
        .unwrap()
        .len();
    buf.truncate(n);
    buf
}

fn playlist(prefix: &str, count: u64, encrypted: bool) -> String {
    let mut s = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:0\n");
    if encrypted {
        s.push_str("#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n");
    }
    for i in 0..count {
        s.push_str(&format!("#EXTINF:4.0,\n{prefix}{i:03}.ts\n"));
    }
    s.push_str("#EXT-X-ENDLIST\n");
    s
}

/// An encrypted episode at `/index.m3u8`; `salt` changes the content.
fn put_episode(cdn: &FakeCdn, count: u64, salt: u64) {
    cdn.serve("/index.m3u8", playlist("seg", count, true));
    cdn.serve("/key.bin", KEY.to_vec());
    for i in 0..count {
        cdn.serve(&format!("/seg{i:03}.ts"), encrypt(i, &plaintext(i, salt)));
    }
}

fn expected(count: u64, salt: u64) -> Vec<u8> {
    (0..count).flat_map(|i| plaintext(i, salt)).collect()
}

fn seg_hits(cdn: &FakeCdn, i: u64) -> usize {
    cdn.hits(&format!("/seg{i:03}.ts")).len()
}

/// Wait until the server has seen a request for `path`. A one-shot fault is
/// only used up once its request arrives: interrupt before that, and the
/// fault hits the resumed download instead.
async fn reached(cdn: &FakeCdn, path: &str) {
    for _ in 0..1000 {
        if !cdn.hits(path).is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no request for {path} reached the server");
}

struct Harness {
    dir: PathBuf,
    engine: Engine,
    events: broadcast::Receiver<Event>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "reelgene-e2e-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn config(dir: &Path) -> EngineConfig {
    EngineConfig {
        db_path: Some(dir.join("queue.db")),
        http: HttpConfig {
            attempts: 2,
            backoff_base: Duration::from_millis(5),
            backoff_max: Duration::from_millis(20),
            read_timeout: Duration::from_secs(20),
            ..HttpConfig::default()
        },
        // One segment at a time keeps the order of requests deterministic.
        segments: 1,
        retry_delays: Vec::new(),
        ..EngineConfig::default()
    }
}

async fn harness_with(tag: &str, tweak: impl FnOnce(&mut EngineConfig)) -> Harness {
    let dir = scratch(tag);
    let mut cfg = config(&dir);
    tweak(&mut cfg);
    let engine = Engine::start(cfg).await.unwrap();
    let events = engine.subscribe();
    Harness {
        dir,
        engine,
        events,
    }
}

async fn harness(tag: &str) -> Harness {
    harness_with(tag, |_| {}).await
}

impl Harness {
    fn out(&self) -> PathBuf {
        self.dir.join("out")
    }

    async fn add(&self, url: &Url, source: &Url) -> EpisodeId {
        let kind = if url.path().ends_with(".m3u8") {
            "hls"
        } else {
            "file"
        };
        let job = NewJob {
            note: Default::default(),
            title: "Test Drama".into(),
            source: source.clone(),
            resolver: "direct".into(),
            spec: json!({ "url": url.as_str(), "kind": kind }),
            episodes: vec![EpisodeRef {
                index: 1,
                title: "ep01".into(),
                hint: json!({}),
                kind: ItemKind::Video,
            }],
            episode_count: 1,
            out_dir: self.out(),
            template: DEFAULT_TEMPLATE.into(),
            quality: Quality::Best,
            replace_existing: false,
        };
        let id = self.engine.add(job).await.unwrap();
        let jobs = self.engine.snapshot().await.unwrap();
        jobs.iter().find(|j| j.id == id).unwrap().episodes[0].id
    }

    /// Wait for an event; on timeout, say what was awaited and what came
    /// instead, on one line (CI shows only a panic's first line).
    async fn until(&mut self, what: &str, mut pred: impl FnMut(&Event) -> bool) -> Event {
        let mut seen: Vec<String> = Vec::new();
        let found = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match self.events.recv().await {
                    Ok(e) if pred(&e) => return e,
                    Ok(e) => {
                        seen.push(brief(&e));
                        if seen.len() > 12 {
                            seen.remove(0);
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => seen.push("(lagged)".into()),
                    Err(broadcast::error::RecvError::Closed) => panic!("the engine went away"),
                }
            }
        })
        .await;
        match found {
            Ok(e) => e,
            Err(_) => panic!(
                "timed out waiting for {what}; last events: {}",
                seen.join(" | ")
            ),
        }
    }

    async fn status(
        &mut self,
        what: &str,
        ep: EpisodeId,
        want: impl Fn(&Status) -> bool,
    ) -> Status {
        match self
            .until(what, |e| matches!(e, Event::Status { episode, status, .. } if *episode == ep && want(status)))
            .await
        {
            Event::Status { status, .. } => status,
            _ => unreachable!(),
        }
    }

    async fn done(&mut self, ep: EpisodeId) -> PathBuf {
        let status = self
            .status("the episode to finish", ep, |s| {
                matches!(s, Status::Done { .. } | Status::Failed { .. })
            })
            .await;
        match status {
            Status::Done { output } => output,
            other => panic!("expected the episode to finish, got {other:?}"),
        }
    }

    async fn failed(&mut self, ep: EpisodeId) -> String {
        match self
            .status("the episode to end", ep, |s| {
                matches!(s, Status::Done { .. } | Status::Failed { .. })
            })
            .await
        {
            Status::Failed { error } => error.detail,
            other => panic!("expected the episode to fail, got {other:?}"),
        }
    }

    /// Wait until `n` segments are done.
    async fn segments_done(&mut self, ep: EpisodeId, n: usize) {
        self.until(&format!("{n} segments done"), |e| {
            matches!(e, Event::Progress(p) if p.episode == ep && p.segments.is_some_and(|(d, _)| d >= n))
        })
        .await;
    }
}

/// One event in a few words, for timeout messages.
fn brief(e: &Event) -> String {
    let text = match e {
        Event::Status {
            episode, status, ..
        } => format!("ep{} {status:?}", episode.0),
        Event::Progress(p) => match p.segments {
            Some((d, t)) => format!("ep{} {d}/{t} segments", p.episode.0),
            None => format!("ep{} {} bytes", p.episode.0, p.bytes),
        },
        Event::Notice {
            episode, notice, ..
        } => format!("ep{} {notice:?}", episode.0),
        other => format!("{other:?}"),
    };
    text.chars().take(90).collect()
}

#[tokio::test]
async fn downloads_and_decrypts_a_whole_episode() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, SEGMENTS, 0);
    let mut h = harness("happy").await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;

    let output = h.done(ep).await;
    assert_eq!(output, h.out().join("Test Drama").join("01 ep01.ts"));
    assert_eq!(std::fs::read(&output).unwrap(), expected(SEGMENTS, 0));
    assert!(
        !h.out().join(".reelgene").exists(),
        "partial files are cleaned up"
    );
    assert_eq!(
        cdn.hits("/key.bin").len(),
        1,
        "the key is fetched once per episode"
    );

    let idle = h
        .until("the batch to end", |e| matches!(e, Event::Idle { .. }))
        .await;
    assert_eq!(
        idle,
        Event::Idle { done: 1, failed: 0 },
        "the batch-finished moment"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn videos_of_one_name_ending_together_all_stay() {
    const AT_ONCE: usize = 6;
    // Without the fix about two rounds in three lost one.
    for round in 0..10 {
        let cdn = FakeCdn::start().await;
        let mut h = harness_with(&format!("one-name-{round}"), |c| c.episodes = AT_ONCE).await;
        h.engine.send(Command::Stop);
        for n in 0..AT_ONCE {
            cdn.serve(&format!("/{n}/movie.mp4"), vec![n as u8 + 1; 2000]);
            let url = cdn.url(&format!("/{n}/movie.mp4"));
            h.add(&url, &url).await;
        }
        h.engine.send(Command::Start);
        h.until("the batch to end", |e| matches!(e, Event::Idle { .. }))
            .await;
        let files = std::fs::read_dir(h.out().join("Test Drama")).unwrap();
        let mut first: Vec<u8> = files
            .map(|f| std::fs::read(f.unwrap().path()).unwrap()[0])
            .collect();
        first.sort_unstable();
        assert_eq!(first, [1, 2, 3, 4, 5, 6], "round {round}");
    }
}

#[tokio::test]
async fn ts_is_kept_with_a_notice_when_there_is_no_ffmpeg() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, 2, 0);
    let mut h = harness("kept-ts").await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;
    let notice = h
        .until(
            "a notice",
            |e| matches!(e, Event::Notice { episode, .. } if *episode == ep),
        )
        .await;
    assert!(
        matches!(
            notice,
            Event::Notice {
                notice: Notice::KeptTs { .. },
                ..
            }
        ),
        "{notice:?}"
    );
}

/// A film with an advert before it, each with an init section of its own.
fn put_advert_and_film(cdn: &FakeCdn, ad: &str, film: &str) {
    cdn.serve(
        "/index.m3u8",
        "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
         #EXT-X-MAP:URI=\"ad.mp4\"\n#EXTINF:4,\na.m4s\n#EXT-X-DISCONTINUITY\n\
         #EXT-X-MAP:URI=\"film.mp4\"\n#EXTINF:4,\nb.m4s\n#EXTINF:4,\nc.m4s\n#EXT-X-ENDLIST\n",
    );
    cdn.serve("/ad.mp4", format!("\0\0\0\x10ftyp{ad}"));
    cdn.serve("/film.mp4", format!("\0\0\0\x10ftyp{film}"));
    for piece in ["a", "b", "c"] {
        cdn.serve(
            &format!("/{piece}.m4s"),
            format!("[moof {piece}]").replace('[', "\0"),
        );
    }
}

#[tokio::test]
async fn one_init_section_under_two_addresses_joins_as_one() {
    let cdn = FakeCdn::start().await;
    put_advert_and_film(&cdn, "same....", "same....");
    let mut h = harness("same-init").await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;
    let output = h.done(ep).await;
    assert_eq!(
        std::fs::read_to_string(&output).unwrap(),
        "\0\0\0\x10ftypsame....\0moof a]\0moof b]\0moof c]",
        "the init section once, and no ffmpeg needed"
    );
}

#[tokio::test]
async fn a_video_that_changes_format_partway_asks_for_ffmpeg_before_downloading() {
    let cdn = FakeCdn::start().await;
    put_advert_and_film(&cdn, "advert..", "film....");
    let mut h = harness("two-inits").await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;
    let error = h.failed(ep).await;
    assert!(error.contains("reelgene ffmpeg"), "{error}");
    assert!(cdn.hits("/b.m4s").is_empty(), "nothing fetched in vain");
}

#[cfg(unix)]
#[tokio::test]
async fn a_video_that_changes_format_partway_is_joined_run_by_run() {
    let cdn = FakeCdn::start().await;
    put_advert_and_film(&cdn, "advert..", "film....");
    let tools = scratch("two-inits-tools");
    let ffmpeg = fake_ffmpeg(&tools, true).await;
    let mut h = harness_with("two-inits-joined", |cfg| cfg.ffmpeg = Some(ffmpeg)).await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;
    let output = h.done(ep).await;
    let saved = std::fs::read(&output).unwrap();
    // The stand-in puts an MP4's start before whatever it is given: once for
    // each run, once more for the whole.
    let run = |body: &str| [mp4_head(), body.as_bytes().to_vec()].concat();
    let expected = [
        mp4_head(),
        run("\0\0\0\x10ftypadvert..\0moof a]"),
        run("\0\0\0\x10ftypfilm....\0moof b]\0moof c]"),
    ]
    .concat();
    assert!(saved == expected, "each run after its own init section");
    assert!(output.extension().is_some_and(|e| e == "mp4"));
    assert!(!h.out().join(".reelgene").exists());
    std::fs::remove_dir_all(&tools).ok();
}

/// The start of an MP4 whose media runs to the end of the file: a picture
/// track, two seconds long.
#[cfg(unix)]
fn mp4_head() -> Vec<u8> {
    let b = |kind: &[u8; 4], body: &[u8]| {
        let mut b = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        b.extend(kind);
        b.extend(body);
        b
    };
    let mut mvhd = vec![0; 12];
    mvhd.extend(1000u32.to_be_bytes());
    mvhd.extend(2000u32.to_be_bytes());
    mvhd.resize(100, 0);
    let trak = |handler: &[u8; 4]| {
        let mut hdlr = vec![0; 8];
        hdlr.extend(handler);
        hdlr.resize(25, 0);
        b(b"trak", &b(b"mdia", &b(b"hdlr", &hdlr)))
    };
    let moov = b(
        b"moov",
        &[b(b"mvhd", &mvhd), trak(b"vide"), trak(b"soun")].concat(),
    );
    [
        b(b"ftyp", b"isom\0\0\x02\0isom"),
        moov,
        b"\0\0\0\0mdat".to_vec(),
    ]
    .concat()
}

/// A stand-in that answers `-version` and copies its first input to its
/// output, as `-c copy` does in size: behind an MP4's start with `mp4`, as
/// it is without, as a broken ffmpeg that still says it succeeded.
#[cfg(unix)]
async fn fake_ffmpeg(dir: &Path, mp4: bool) -> reelgene_core::mux::Ffmpeg {
    use std::os::unix::fs::PermissionsExt;
    let head = dir.join("head.mp4");
    std::fs::write(&head, if mp4 { mp4_head() } else { Vec::new() }).unwrap();
    let path = dir.join("ffmpeg");
    std::fs::write(
        &path,
        format!(
            r#"#!/bin/sh
[ "$1" = -version ] && {{ echo "ffmpeg version 9.0-test"; exit 0; }}
input=
while [ $# -gt 1 ]; do
  [ "$1" = -i ] && [ -z "$input" ] && input=${{2#file:}}
  shift
done
cat "{}" "$input" > "${{1#file:}}"
"#,
            head.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    reelgene_core::mux::Ffmpeg::probe(&path).await.unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn an_mp4_made_by_ffmpeg_leaves_no_partial_files_behind() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, 2, 0);
    let tools = scratch("remux-tools");
    let ffmpeg = fake_ffmpeg(&tools, true).await;
    let mut h = harness_with("remux", |cfg| cfg.ffmpeg = Some(ffmpeg)).await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;

    let output = h.done(ep).await;
    assert_eq!(output, h.out().join("Test Drama").join("01 ep01.mp4"));
    let saved = std::fs::read(&output).unwrap();
    assert!(saved.starts_with(&mp4_head()) && saved.ends_with(&expected(2, 0)));
    assert!(
        !h.out().join(".reelgene").exists(),
        "the parts and the joined TS go once the MP4 is saved"
    );
    std::fs::remove_dir_all(&tools).ok();
}

#[cfg(unix)]
#[tokio::test]
async fn an_mp4_that_cannot_be_read_is_not_kept_in_place_of_the_ts() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, 2, 0);
    let tools = scratch("remux-broken-tools");
    let ffmpeg = fake_ffmpeg(&tools, false).await;
    let mut h = harness_with("remux-broken", |cfg| cfg.ffmpeg = Some(ffmpeg)).await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;

    let notice = h
        .until(
            "a notice",
            |e| matches!(e, Event::Notice { episode, .. } if *episode == ep),
        )
        .await;
    let Event::Notice {
        notice: Notice::KeptTs { reason },
        ..
    } = notice
    else {
        panic!("expected the TS kept, got {notice:?}");
    };
    assert!(reason.contains("not a readable MP4"), "{reason}");
    let output = h.done(ep).await;
    assert_eq!(output, h.out().join("Test Drama").join("01 ep01.ts"));
    assert_eq!(std::fs::read(&output).unwrap(), expected(2, 0));
    std::fs::remove_dir_all(&tools).ok();
}

#[tokio::test]
async fn resume_refetches_only_the_missing_segment() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, SEGMENTS, 0);
    // A 404 is permanent: the episode fails as a whole, its other segments stay.
    cdn.fail("/seg003.ts", [Fault::Status(404, None)]);
    let mut h = harness("resume").await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;

    let error = h.failed(ep).await;
    assert!(error.contains("404"), "{error}");
    let jobs = h.engine.snapshot().await.unwrap();
    assert!(
        matches!(&jobs[0].episodes[0].status, Status::Failed { error }
            if error.kind == FailureKind::NotFound),
        "{:?}",
        jobs[0].episodes[0].status
    );
    assert!(
        !h.out().join("Test Drama").exists(),
        "nothing is assembled from a partial set"
    );
    let before: Vec<usize> = (0..SEGMENTS).map(|i| seg_hits(&cdn, i)).collect();

    h.engine.send(Command::Resume(Target::Episode(ep)));
    let output = h.done(ep).await;
    for i in 0..SEGMENTS {
        let after = seg_hits(&cdn, i);
        if i == 3 {
            assert!(after > before[i as usize], "the missing segment is fetched");
        } else {
            assert_eq!(after, before[i as usize], "segment {i} was on disk already");
        }
    }
    assert_eq!(std::fs::read(output).unwrap(), expected(SEGMENTS, 0));
    assert_eq!(
        cdn.hits("/index.m3u8").len(),
        2,
        "re-resolved, never replayed from storage"
    );
}

#[tokio::test]
async fn a_changed_playlist_discards_stale_progress() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, SEGMENTS, 0);
    cdn.fail("/seg005.ts", [Fault::Status(404, None)]);
    let mut h = harness("changed").await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;
    h.failed(ep).await;

    // Re-packaged into a shorter, different encode. Splicing the old parts in
    // would make a file that plays and then falls apart.
    put_episode(&cdn, 3, 100);
    let before: Vec<usize> = (0..3).map(|i| seg_hits(&cdn, i)).collect();
    h.engine.send(Command::Resume(Target::Episode(ep)));
    let restarted = h
        .until("the restart notice", |e| {
            matches!(
                e,
                Event::Notice {
                    notice: Notice::Restarted,
                    ..
                }
            )
        })
        .await;
    assert!(matches!(restarted, Event::Notice { episode, .. } if episode == ep));
    let output = h.done(ep).await;
    for i in 0..3 {
        assert!(
            seg_hits(&cdn, i) > before[i as usize],
            "segment {i} is fetched again"
        );
    }
    assert_eq!(std::fs::read(output).unwrap(), expected(3, 100));
}

#[tokio::test]
async fn an_expired_url_is_re_resolved_and_the_download_continues() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, SEGMENTS, 0);
    cdn.fail("/seg002.ts", [Fault::Status(403, None)]);
    let mut h = harness("expired").await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;

    let notice = h
        .until("a notice", |e| matches!(e, Event::Notice { .. }))
        .await;
    assert!(matches!(
        notice,
        Event::Notice {
            notice: Notice::UrlExpired { attempt: 1 },
            ..
        }
    ));
    let output = h.done(ep).await;
    assert_eq!(std::fs::read(output).unwrap(), expected(SEGMENTS, 0));
    assert_eq!(cdn.hits("/index.m3u8").len(), 2);
    assert_eq!(
        (seg_hits(&cdn, 0), seg_hits(&cdn, 1)),
        (1, 1),
        "done segments are kept"
    );
}

#[tokio::test]
async fn pause_keeps_progress_and_resume_continues() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, SEGMENTS, 0);
    cdn.fail("/seg003.ts", [Fault::Stall(Duration::from_secs(60))]);
    let mut h = harness("pause").await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;

    h.segments_done(ep, 3).await;
    reached(&cdn, "/seg003.ts").await;
    h.engine.send(Command::Pause(Target::Episode(ep)));
    h.status("the pause", ep, |s| *s == Status::Paused).await;
    let snapshot = h.engine.snapshot().await.unwrap();
    assert_eq!(snapshot[0].episodes[0].status, Status::Paused);

    h.engine.send(Command::Resume(Target::All));
    let output = h.done(ep).await;
    assert_eq!(std::fs::read(output).unwrap(), expected(SEGMENTS, 0));
    for i in 0..3 {
        assert_eq!(seg_hits(&cdn, i), 1, "segment {i} survived the pause");
    }
}

#[tokio::test]
async fn a_pause_survives_stopping_and_quitting_right_after_it() {
    for quit in [false, true] {
        let cdn = FakeCdn::start().await;
        put_episode(&cdn, SEGMENTS, 0);
        cdn.fail("/seg003.ts", [Fault::Stall(Duration::from_secs(60))]);
        let mut h = harness(&format!("pause-then-{quit}")).await;
        let url = cdn.url("/index.m3u8");
        let ep = h.add(&url, &url).await;
        reached(&cdn, "/seg003.ts").await;
        // Before the worker has had time to stop.
        h.engine.send(Command::Pause(Target::Episode(ep)));
        if quit {
            h.engine.shutdown().await;
            h.engine = Engine::start(config(&h.dir)).await.unwrap();
        } else {
            h.engine.send(Command::Stop);
            h.status("the worker to stop", ep, |s| {
                matches!(s, Status::Paused | Status::Queued)
            })
            .await;
        }
        let jobs = h.engine.snapshot().await.unwrap();
        assert_eq!(jobs[0].episodes[0].status, Status::Paused, "quit: {quit}");
    }
}

#[tokio::test]
async fn closing_the_program_mid_download_resumes_on_the_next_start() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, SEGMENTS, 0);
    cdn.fail("/seg004.ts", [Fault::Stall(Duration::from_secs(60))]);
    let mut h = harness("restart").await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;
    h.segments_done(ep, 4).await;
    reached(&cdn, "/seg004.ts").await;

    tokio::time::timeout(Duration::from_secs(10), h.engine.shutdown())
        .await
        .expect("shutdown waits for workers, but not forever");

    // A new engine on the same database picks the queue up by itself.
    let engine = Engine::start(config(&h.dir)).await.unwrap();
    h.events = engine.subscribe();
    let snapshot = engine.snapshot().await.unwrap();
    assert_eq!(snapshot.len(), 1, "the queue survived");
    h.engine = engine;
    let output = h.done(ep).await;
    assert_eq!(std::fs::read(output).unwrap(), expected(SEGMENTS, 0));
    for i in 0..4 {
        assert_eq!(seg_hits(&cdn, i), 1, "segment {i} was not fetched twice");
    }

    // And a finished queue does no work at all on the next start.
    h.engine.shutdown().await;
    let hits = cdn.hits("/index.m3u8").len();
    let engine = Engine::start(config(&h.dir)).await.unwrap();
    let snapshot = engine.snapshot().await.unwrap();
    assert!(matches!(
        snapshot[0].episodes[0].status,
        Status::Done { .. }
    ));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        cdn.hits("/index.m3u8").len(),
        hits,
        "a finished episode is not even resolved"
    );
    engine.shutdown().await;
}

/// Two reelgenes with a data folder each (a portable copy beside an
/// installed one) count their episodes from 1 both.
#[tokio::test]
async fn two_queues_saving_to_one_folder_keep_their_parts_apart() {
    let (cdn_a, cdn_b) = (FakeCdn::start().await, FakeCdn::start().await);
    let (mut a, mut b) = (harness("queue-a").await, harness("queue-b").await);
    let out = a.out();
    let mut eps = Vec::new();
    for (h, cdn, salt) in [(&mut a, &cdn_a, 0), (&mut b, &cdn_b, 1)] {
        put_episode(cdn, SEGMENTS, salt);
        cdn.fail("/seg004.ts", [Fault::Stall(Duration::from_secs(60))]);
        let url = cdn.url("/index.m3u8");
        let found = h.engine.discover(&url, None).await.unwrap();
        h.engine
            .add(found.into_job(url, out.clone()))
            .await
            .unwrap();
        let ep = h.engine.snapshot().await.unwrap()[0].episodes[0].id;
        h.segments_done(ep, 4).await;
        reached(cdn, "/seg004.ts").await;
        h.engine.send(Command::Pause(Target::All));
        h.status("the pause", ep, |s| *s == Status::Paused).await;
        eps.push(ep);
    }
    assert_eq!(eps[0], eps[1], "or this tests nothing");
    for (h, cdn, salt) in [(&mut a, &cdn_a, 0), (&mut b, &cdn_b, 1)] {
        h.engine.send(Command::Resume(Target::All));
        let output = h.done(eps[0]).await;
        assert_eq!(std::fs::read(output).unwrap(), expected(SEGMENTS, salt));
        for i in 0..4 {
            assert_eq!(seg_hits(cdn, i), 1, "segment {i} was not fetched twice");
        }
    }
    assert!(!out.join(".reelgene").exists());
}

#[tokio::test]
async fn a_single_file_resumes_byte_by_byte() {
    let cdn = FakeCdn::start().await;
    let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    cdn.serve("/movie.mp4", data.clone());
    cdn.fail("/movie.mp4", [Fault::Cut(100_000)]);
    let mut h = harness("file").await;
    let url = cdn.url("/movie.mp4");
    let ep = h.add(&url, &url).await;

    let output = h.done(ep).await;
    assert_eq!(output, h.out().join("Test Drama").join("01 ep01.mp4"));
    assert_eq!(std::fs::read(output).unwrap(), data);
    let ranges: Vec<_> = cdn
        .hits("/movie.mp4")
        .into_iter()
        .map(|h| h.range)
        .collect();
    assert_eq!(ranges, [None, Some("bytes=100000-".to_owned())]);
}

#[tokio::test]
async fn removing_a_paused_episode_deletes_its_partial_files() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, SEGMENTS, 0);
    cdn.fail("/seg002.ts", [Fault::Stall(Duration::from_secs(60))]);
    let mut h = harness("remove").await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;
    h.segments_done(ep, 2).await;
    assert!(h.out().join(".reelgene").exists());

    h.engine.send(Command::Remove {
        target: Target::Episode(ep),
        delete_output: false,
    });
    h.until(
        "the removal",
        |e| matches!(e, Event::Removed { episode, .. } if *episode == ep),
    )
    .await;
    assert!(!h.out().join(".reelgene").exists());
    assert!(
        h.engine.snapshot().await.unwrap().is_empty(),
        "the job went with its last episode"
    );
}

/// A folder nothing can be deleted from, as a file open in a player on
/// Windows cannot.
#[cfg(unix)]
#[tokio::test]
async fn a_file_that_cannot_be_deleted_keeps_its_place_in_the_queue() {
    use std::os::unix::fs::PermissionsExt;
    let lock = |dir: &Path, on: bool| {
        let mode = if on { 0o555 } else { 0o755 };
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let cdn = FakeCdn::start().await;
    cdn.serve("/movie.mp4", vec![1u8; 2000]);
    let mut h = harness("undeletable").await;
    let url = cdn.url("/movie.mp4");
    let ep = h.add(&url, &url).await;
    let output = h.done(ep).await;
    let remove = || Command::Remove {
        target: Target::All,
        delete_output: true,
    };
    lock(output.parent().unwrap(), true);
    h.engine.send(remove());
    let notice = h
        .until("the refusal", |e| {
            matches!(e, Event::Notice { .. } | Event::Removed { .. })
        })
        .await;
    lock(output.parent().unwrap(), false);
    assert!(
        matches!(&notice, Event::Notice { notice: Notice::NotDeleted { path, .. }, .. } if *path == output),
        "{notice:?}"
    );
    let jobs = h.engine.snapshot().await.unwrap();
    assert!(matches!(jobs[0].episodes[0].status, Status::Done { .. }));

    h.engine.send(remove());
    h.until("the removal", |e| matches!(e, Event::Removed { .. }))
        .await;
    assert!(!output.exists(), "the second try deletes it");
}

#[tokio::test]
async fn a_queue_that_cannot_be_written_is_said_once_and_downloads_go_on() {
    let cdn = FakeCdn::start().await;
    for i in 0..2 {
        cdn.serve(&format!("/{i}.mp4"), vec![1u8; 2000]);
    }
    let mut h = harness("unsaved").await;
    // Every change of an episode's state now fails, as on a full disk.
    rusqlite::Connection::open(h.dir.join("queue.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER full BEFORE UPDATE OF state ON episode
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        )
        .unwrap();
    let mut said = 0;
    for i in 0..2 {
        let url = cdn.url(&format!("/{i}.mp4"));
        let ep = h.add(&url, &url).await;
        h.until("the end", |e| {
            said += usize::from(matches!(e, Event::NotSaved { .. }));
            matches!(e, Event::Status { episode, status: Status::Done { .. }, .. } if *episode == ep)
        })
        .await;
    }
    assert_eq!(said, 1);
}

#[tokio::test]
async fn a_transient_failure_waits_and_retries_by_itself() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, 2, 0);
    // Both HTTP attempts get a 503, so the episode fails transiently once.
    cdn.fail(
        "/seg001.ts",
        [Fault::Status(503, Some(0)), Fault::Status(503, Some(0))],
    );
    let mut h = harness_with("retry", |c| {
        c.retry_delays = vec![Duration::from_millis(50)]
    })
    .await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;

    let waiting = h
        .status("the wait", ep, |s| matches!(s, Status::Waiting { .. }))
        .await;
    assert!(
        matches!(waiting, Status::Waiting { ref error, .. } if error.detail.contains("503")),
        "{waiting:?}"
    );
    let output = h.done(ep).await;
    assert_eq!(std::fs::read(output).unwrap(), expected(2, 0));
}

#[tokio::test]
async fn a_public_page_cannot_send_the_engine_into_the_local_network() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, 2, 0);
    let mut h = harness("ssrf").await;
    let public = Url::parse("https://site.example/drama/1").unwrap();
    let ep = h.add(&cdn.url("/index.m3u8"), &public).await;
    let error = h.failed(ep).await;
    assert!(error.contains("local network"), "{error}");
    assert!(
        cdn.hits("/index.m3u8").is_empty(),
        "not a single request went out"
    );
}

#[tokio::test]
async fn drm_is_refused_by_name_and_not_retried() {
    let cdn = FakeCdn::start().await;
    cdn.serve(
        "/drm.m3u8",
        "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"skd://x\",KEYFORMAT=\"com.apple.streamingkeydelivery\"\n\
         #EXTINF:4.0,\na.ts\n#EXT-X-ENDLIST\n",
    );
    let mut h = harness_with("drm", |c| c.retry_delays = vec![Duration::from_millis(10)]).await;
    let url = cdn.url("/drm.m3u8");
    let ep = h.add(&url, &url).await;
    let error = h.failed(ep).await;
    assert!(
        error.contains("DRM") && error.contains("FairPlay"),
        "{error}"
    );
    assert_eq!(cdn.hits("/drm.m3u8").len(), 1);
}

#[tokio::test]
async fn separate_audio_is_downloaded_and_kept_next_to_the_video_without_ffmpeg() {
    let cdn = FakeCdn::start().await;
    cdn.serve(
        "/master.m3u8",
        "#EXTM3U\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"Main\",DEFAULT=YES,URI=\"audio.m3u8\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,AUDIO=\"aud\"\nlow.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720,AUDIO=\"aud\"\nhigh.m3u8\n",
    );
    cdn.serve("/high.m3u8", playlist("v", 2, false));
    cdn.serve("/audio.m3u8", playlist("a", 2, false));
    for i in 0..2 {
        cdn.serve(&format!("/v{i:03}.ts"), format!("video{i}"));
        cdn.serve(&format!("/a{i:03}.ts"), format!("audio{i}"));
    }
    let mut h = harness("audio").await;
    let url = cdn.url("/master.m3u8");
    let ep = h.add(&url, &url).await;

    let output = h.done(ep).await;
    assert_eq!(std::fs::read_to_string(&output).unwrap(), "video0video1");
    let audio = output.with_extension("audio.ts");
    assert_eq!(std::fs::read_to_string(&audio).unwrap(), "audio0audio1");
    assert!(cdn.hits("/low.m3u8").is_empty(), "best quality was picked");
}

/// A site whose answer the test sets, and may change while it runs.
#[derive(Clone, Default)]
struct Site(std::sync::Arc<std::sync::Mutex<Offer>>);

impl Site {
    fn answer(&self, offer: Offer) {
        *self.0.lock().unwrap() = offer;
    }

    fn registered(&self) -> impl FnOnce(&mut EngineConfig) + use<> {
        let site = self.clone();
        move |c| c.registry.add(Box::new(site))
    }
}

#[async_trait::async_trait]
impl Resolver for Site {
    fn id(&self) -> &'static str {
        "site"
    }

    fn matches(&self, url: &Url) -> bool {
        url.path() == "/watch"
    }

    async fn discover(&self, _: &Url, _: Ctx<'_>) -> Result<Discovered, Error> {
        Ok(Discovered {
            title: "Clip".into(),
            spec: json!({}),
            episodes: vec![EpisodeRef {
                index: 1,
                title: "Clip".into(),
                hint: json!({}),
                kind: ItemKind::Video,
            }],
        })
    }

    async fn resolve(&self, _: &Value, _: &Value, _: Ctx<'_>) -> Result<Resolved, Error> {
        unreachable!("the engine asks for the offer")
    }

    async fn offer(&self, _: &Value, _: &Value, _: Ctx<'_>) -> Result<Offer, Error> {
        Ok(self.0.lock().unwrap().clone())
    }
}

const PICTURE: usize = 300_000;
const SOUND: usize = 50_000;
const CHUNK: u64 = 100_000;

/// `/1080.mp4`, `/720.mp4` and `/sound.m4a` on the server, as files of
/// their own; bytes that differ from each other.
fn put_apart(cdn: &FakeCdn) -> Apart {
    let file = |path: &str, height: Option<u32>, len: usize, salt: usize| {
        let body: Vec<u8> = (0..len).map(|i| ((i + salt) % 251) as u8).collect();
        cdn.serve(path, body);
        MediaFile {
            url: cdn.url(path),
            headers: vec![("Referer".into(), "https://site.example/".into())],
            id: path.to_owned(),
            ext: path.rsplit_once('.').unwrap().1.to_owned(),
            grade: Grade {
                height,
                bitrate: len as u64 * 8,
                size: Some(len as u64),
            },
            chunk: Some(CHUNK),
            pieces: None,
        }
    };
    Apart {
        pictures: vec![
            file("/720.mp4", Some(720), PICTURE / 2, 1),
            file("/1080.mp4", Some(1080), PICTURE, 2),
        ],
        sound: file("/sound.m4a", None, SOUND, 3),
    }
}

fn whole_file(url: Url, height: u32) -> Whole {
    Whole {
        from: Resolved {
            url,
            kind: MediaKind::File,
            headers: Vec::new(),
        },
        grade: Grade {
            height: Some(height),
            ..Grade::default()
        },
        chunk: None,
        pieces: None,
        master: None,
    }
}

fn only(apart: Apart) -> Offer {
    Offer {
        whole: None,
        apart: Some(apart),
    }
}

fn sent(cdn: &FakeCdn, path: &str) -> Vec<String> {
    let hits = cdn.hits(path).into_iter();
    hits.map(|h| h.range.unwrap_or_default()).collect()
}

async fn add_clip(h: &Harness, cdn: &FakeCdn, quality: Quality) -> EpisodeId {
    let page = cdn.url("/watch");
    let found = h.engine.discover(&page, None).await.unwrap();
    let mut job = found.into_job(page, h.out());
    job.quality = quality;
    let id = h.engine.add(job).await.unwrap();
    let jobs = h.engine.snapshot().await.unwrap();
    jobs.into_iter().find(|j| j.id == id).unwrap().episodes[0].id
}

#[cfg(unix)]
#[tokio::test]
async fn picture_and_sound_in_two_files_are_downloaded_and_joined() {
    let cdn = FakeCdn::start().await;
    let site = Site::default();
    site.answer(only(put_apart(&cdn)));
    let tools = scratch("apart-tools");
    let ffmpeg = fake_ffmpeg(&tools, true).await;
    let mut h = harness_with("apart", |c| {
        c.ffmpeg = Some(ffmpeg);
        site.registered()(c);
    })
    .await;
    let ep = add_clip(&h, &cdn, Quality::Best).await;
    let last = h
        .until("both files", |e| {
            matches!(e, Event::Progress(p) if p.episode == ep && p.bytes == (PICTURE + SOUND) as u64)
        })
        .await;
    let Event::Progress(p) = last else {
        unreachable!()
    };
    assert_eq!(p.total, Some((PICTURE + SOUND) as u64), "one size for both");
    let output = h.done(ep).await;
    assert_eq!(output, h.out().join("Clip.mp4"));
    let picture = &cdn.hits("/1080.mp4")[0];
    assert_eq!(picture.headers["referer"], "https://site.example/");
    assert_eq!(
        sent(&cdn, "/1080.mp4"),
        [
            "bytes=0-99999",
            "bytes=100000-199999",
            "bytes=200000-299999"
        ]
    );
    assert_eq!(sent(&cdn, "/sound.m4a"), ["bytes=0-99999"]);
    assert!(cdn.hits("/720.mp4").is_empty(), "the best was asked for");
    assert!(!h.out().join(".reelgene").exists());

    let ep = add_clip(&h, &cdn, Quality::Height(900)).await;
    h.done(ep).await;
    assert_eq!(cdn.hits("/720.mp4").len(), 2);
    std::fs::remove_dir_all(&tools).ok();
}

#[tokio::test]
async fn without_ffmpeg_a_whole_file_is_taken_else_the_sound_is_saved_beside() {
    let cdn = FakeCdn::start().await;
    cdn.serve("/360.mp4", vec![9u8; 1000]);
    let site = Site::default();
    let whole = || Some(whole_file(cdn.url("/360.mp4"), 360));
    site.answer(Offer {
        whole: whole(),
        apart: Some(put_apart(&cdn)),
    });
    let mut h = harness_with("apart-no-ffmpeg", site.registered()).await;
    let page = cdn.url("/watch");
    let found = h.engine.discover(&page, None).await.unwrap();
    let options = h.engine.qualities(&page, &found).await.unwrap();
    assert!(options.is_empty(), "one file it can use: {options:?}");
    let ep = add_clip(&h, &cdn, Quality::Best).await;
    let output = h.done(ep).await;
    assert_eq!(std::fs::read(&output).unwrap(), vec![9u8; 1000]);
    assert!(cdn.hits("/1080.mp4").is_empty());

    site.answer(only(put_apart(&cdn)));
    let ep = add_clip(&h, &cdn, Quality::Best).await;
    let notice = h
        .until("a notice", |e| matches!(e, Event::Notice { .. }))
        .await;
    let Event::Notice {
        notice: Notice::AudioSeparate { path, reason },
        ..
    } = notice
    else {
        panic!("expected the sound beside the video, got {notice:?}");
    };
    assert!(reason.contains("ffmpeg"), "{reason}");
    let output = h.done(ep).await;
    assert_eq!(output, h.out().join("Clip (2).mp4"));
    assert_eq!(path, h.out().join("Clip (2).audio.m4a"));
    assert_eq!(std::fs::read(&output).unwrap().len(), PICTURE);
    assert_eq!(std::fs::read(&path).unwrap().len(), SOUND);
}

const PIECES: u64 = 4;

/// `track` in pieces at `/<at>/<track>/init`, `…/0`, `…/1`, as a DASH
/// manifest lists them. What is in them does not depend on `at`.
fn put_pieces(cdn: &FakeCdn, at: &str, track: &str) -> MediaPlaylist {
    let put = |name: &str| {
        let path = format!("/{at}/{track}/{name}");
        cdn.serve(&path, piece(track, name));
        cdn.url(&path)
    };
    let init = InitSection {
        url: put("init"),
        byterange: None,
        key: None,
    };
    let segments = (0..PIECES).map(|i| Segment {
        seq: i + 1,
        url: put(&i.to_string()),
        duration: 4.0,
        byterange: None,
        key: None,
        init: Some(0),
        discontinuity: false,
    });
    MediaPlaylist {
        is_vod: true,
        segments: segments.collect(),
        inits: vec![init],
        ..Default::default()
    }
}

fn piece(track: &str, name: &str) -> Vec<u8> {
    format!("\0{track} {name};").into_bytes()
}

fn joined(track: &str) -> Vec<u8> {
    let names = (0..PIECES).map(|i| i.to_string());
    std::iter::once("init".to_owned())
        .chain(names)
        .flat_map(|name| piece(track, &name))
        .collect()
}

/// The formats of `put_apart`, but in pieces under `/<at>/`.
fn put_apart_pieces(cdn: &FakeCdn, at: &str) -> Apart {
    let mut apart = put_apart(cdn);
    for file in apart.pictures.iter_mut().chain([&mut apart.sound]) {
        let track = file.id.trim_start_matches('/').split('.').next().unwrap();
        file.pieces = Some(put_pieces(cdn, at, track));
        file.url = cdn.url("/manifest.mpd");
    }
    apart
}

#[tokio::test]
async fn a_video_in_pieces_goes_on_from_new_addresses() {
    let cdn = FakeCdn::start().await;
    let site = Site::default();
    site.answer(only(put_apart_pieces(&cdn, "monday")));
    cdn.fail("/monday/1080/2", [Fault::Stall(Duration::from_secs(60))]);
    let mut h = harness_with("pieces", site.registered()).await;
    let page = cdn.url("/watch");
    let found = h.engine.discover(&page, None).await.unwrap();
    let options = h.engine.qualities(&page, &found).await.unwrap();
    let heights: Vec<u32> = options.iter().map(|o| o.height).collect();
    assert_eq!(heights, [1080, 720]);

    let ep = add_clip(&h, &cdn, Quality::Best).await;
    h.segments_done(ep, 2).await;
    reached(&cdn, "/monday/1080/2").await;
    h.engine.send(Command::Pause(Target::Episode(ep)));
    h.status("the pause", ep, |s| *s == Status::Paused).await;

    site.answer(only(put_apart_pieces(&cdn, "tuesday")));
    h.engine.send(Command::Resume(Target::All));
    let notice = h
        .until("a notice", |e| matches!(e, Event::Notice { .. }))
        .await;
    let Event::Notice {
        notice: Notice::AudioSeparate { path: sound, .. },
        ..
    } = notice
    else {
        panic!("without ffmpeg the sound is saved beside, got {notice:?}");
    };
    let output = h.done(ep).await;
    assert_eq!(output, h.out().join("Clip.mp4"));
    assert_eq!(std::fs::read(&output).unwrap(), joined("1080"));
    assert_eq!(sound, h.out().join("Clip.audio.m4a"));
    assert_eq!(std::fs::read(&sound).unwrap(), joined("sound"));
    for (i, times) in [0, 0, 1, 1].iter().enumerate() {
        let path = format!("/tuesday/1080/{i}");
        assert_eq!(cdn.hits(&path).len(), *times, "{path}");
    }
    let hit = &cdn.hits("/tuesday/1080/3")[0];
    assert_eq!(hit.headers["referer"], "https://site.example/");
    assert!(cdn.hits("/manifest.mpd").is_empty(), "it was read already");
    assert!(cdn.hits("/tuesday/720/0").is_empty());
    assert!(!h.out().join(".reelgene").exists());
}

#[tokio::test]
async fn one_track_in_pieces_is_a_video_by_itself() {
    let cdn = FakeCdn::start().await;
    let site = Site::default();
    let mut whole = whole_file(cdn.url("/manifest.mpd"), 720);
    whole.pieces = Some(put_pieces(&cdn, "silent", "720"));
    site.answer(Offer {
        whole: Some(whole),
        apart: None,
    });
    let mut h = harness_with("pieces-silent", site.registered()).await;
    let page = cdn.url("/watch");
    let found = h.engine.discover(&page, None).await.unwrap();
    let options = h.engine.qualities(&page, &found).await.unwrap();
    assert!(options.is_empty(), "nothing to choose: {options:?}");
    let ep = add_clip(&h, &cdn, Quality::Best).await;
    let output = h.done(ep).await;
    assert_eq!(output, h.out().join("Clip.mp4"));
    assert_eq!(std::fs::read(&output).unwrap(), joined("720"));
}

#[tokio::test]
async fn pieces_encrypted_without_the_site_saying_so_are_refused() {
    let cdn = FakeCdn::start().await;
    let site = Site::default();
    site.answer(only(put_apart_pieces(&cdn, "a")));
    let mut init = b"\0\0\0\x18ftypiso5\0\0\0\0 moov stsd \0\0\0\x99".to_vec();
    init.extend(b"encv\0\0\0\0\0\0\0\x01");
    cdn.serve("/a/1080/init", init);
    let mut h = harness_with("pieces-drm", site.registered()).await;
    let ep = add_clip(&h, &cdn, Quality::Best).await;
    let error = h.failed(ep).await;
    assert!(error.contains("Common Encryption"), "{error}");
    assert!(cdn.hits("/a/1080/0").is_empty(), "nothing was fetched");
}

#[cfg(unix)]
#[tokio::test]
async fn files_apart_are_chosen_for_what_the_whole_one_lacks() {
    let cdn = FakeCdn::start().await;
    cdn.serve("/360.mp4", vec![9u8; 1000]);
    let site = Site::default();
    site.answer(Offer {
        whole: Some(whole_file(cdn.url("/360.mp4"), 360)),
        apart: Some(put_apart(&cdn)),
    });
    let tools = scratch("apart-choice-tools");
    let ffmpeg = fake_ffmpeg(&tools, true).await;
    let mut h = harness_with("apart-choice", |c| {
        c.ffmpeg = Some(ffmpeg);
        site.registered()(c);
    })
    .await;
    let page = cdn.url("/watch");
    let found = h.engine.discover(&page, None).await.unwrap();
    let options = h.engine.qualities(&page, &found).await.unwrap();
    let got: Vec<_> = options.iter().map(|o| (o.height, o.size)).collect();
    let with_sound = |n: usize| Some((n + SOUND) as u64);
    assert_eq!(
        got,
        [
            (1080, with_sound(PICTURE)),
            (720, with_sound(PICTURE / 2)),
            (360, None)
        ]
    );
    // What is told is what is downloaded, for every setting.
    for (want, path) in [
        (Quality::Best, "/1080.mp4"),
        (Quality::Height(720), "/720.mp4"),
        (Quality::Height(480), "/360.mp4"),
        (Quality::Height(144), "/360.mp4"),
        (Quality::Worst, "/360.mp4"),
    ] {
        let told = reelgene_core::engine::choose(&options, want).unwrap();
        assert_eq!(path, format!("/{}.mp4", told.height), "{want:?}");
        let before = cdn.hits(path).len();
        let ep = add_clip(&h, &cdn, want).await;
        h.done(ep).await;
        assert!(cdn.hits(path).len() > before, "{want:?} takes {path}");
    }
    std::fs::remove_dir_all(&tools).ok();
}

#[tokio::test]
async fn files_apart_go_on_where_they_were_after_a_pause_and_a_restart() {
    let cdn = FakeCdn::start().await;
    let site = Site::default();
    site.answer(only(put_apart(&cdn)));
    let stall = Fault::Stall(Duration::from_secs(60));
    // Each stops in its own place: the picture in its third chunk, the
    // sound partway through its only one.
    let pass = || Fault::Cut(usize::MAX);
    cdn.fail("/1080.mp4", [pass(), pass(), stall.clone()]);
    cdn.fail("/sound.m4a", [Fault::Cut(20_000), stall]);
    let mut h = harness_with("apart-resume", site.registered()).await;
    let ep = add_clip(&h, &cdn, Quality::Best).await;
    let wait = |path: &'static str, n: usize| {
        let cdn = &cdn;
        async move {
            while cdn.hits(path).len() < n {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    };
    wait("/1080.mp4", 3).await;
    wait("/sound.m4a", 2).await;
    h.engine.shutdown().await;

    let mut again = config(&h.dir);
    site.registered()(&mut again);
    h.engine = Engine::start(again).await.unwrap();
    h.events = h.engine.subscribe();
    let output = h.done(ep).await;
    let saved = std::fs::read(&output).unwrap();
    assert!((0..PICTURE).all(|i| saved[i] == ((i + 2) % 251) as u8));
    assert_eq!(saved.len(), PICTURE);
    let ranges = sent(&cdn, "/1080.mp4");
    assert_eq!(ranges[2..], ["bytes=200000-299999", "bytes=200000-299999"]);
    let ranges = sent(&cdn, "/sound.m4a");
    assert_eq!(ranges[1..], ["bytes=20000-119999", "bytes=20000-119999"]);
    let checked = |path: &str| {
        let hits = cdn.hits(path);
        hits.last().unwrap().headers.contains_key("if-range")
    };
    assert!(checked("/1080.mp4") && checked("/sound.m4a"), "both ETags");
}

#[tokio::test]
async fn links_that_keep_expiring_are_renewed_while_the_files_get_further() {
    let cdn = FakeCdn::start().await;
    let site = Site::default();
    let mut apart = put_apart(&cdn);
    for p in &mut apart.pictures {
        p.chunk = Some(40_000); // eight of them
    }
    site.answer(only(apart));
    let refused = || Fault::Status(403, None);
    let pass = || Fault::Cut(usize::MAX);
    // Six links that each last for one chunk.
    let faults = (0..6).flat_map(|_| [pass(), refused()]);
    cdn.fail("/1080.mp4", faults);
    let mut h = harness_with("apart-expiry", site.registered()).await;
    let ep = add_clip(&h, &cdn, Quality::Best).await;
    let output = h.done(ep).await;
    assert_eq!(std::fs::read(&output).unwrap().len(), PICTURE);
}

#[tokio::test]
async fn a_link_that_never_works_ends_while_the_other_file_gets_further() {
    for (dead, moving) in [("/1080.mp4", "/sound.m4a"), ("/sound.m4a", "/1080.mp4")] {
        let cdn = FakeCdn::start().await;
        let site = Site::default();
        let mut apart = put_apart(&cdn);
        for p in apart.pictures.iter_mut().chain([&mut apart.sound]) {
            p.chunk = Some(4_000);
        }
        site.answer(only(apart));
        // Every try, one file gets a chunk before the other is refused.
        let refused = || Fault::Late(Duration::from_millis(200), 403);
        cdn.fail(dead, (0..12).map(|_| refused()));
        let stall = || Fault::Stall(Duration::from_secs(60));
        let chunk = || Fault::Cut(usize::MAX);
        cdn.fail(moving, (0..12).flat_map(|_| [chunk(), stall()]));
        let mut h = harness_with("apart-dead", site.registered()).await;
        let ep = add_clip(&h, &cdn, Quality::Best).await;
        let error = h.failed(ep).await;
        assert!(error.contains("403"), "{error}");
        assert_eq!(cdn.hits(dead).len(), 4, "tries of {dead}");
        assert!(cdn.hits(moving).len() > 4, "{moving} did move");
    }
}

#[tokio::test]
async fn another_encode_starts_over_instead_of_being_spliced() {
    let cdn = FakeCdn::start().await;
    let site = Site::default();
    let first = put_apart(&cdn);
    let mut second = first.clone();
    second.pictures[1].id = "/1080.mp4 encoded again".into();
    site.answer(only(first));
    let stall = Fault::Stall(Duration::from_secs(60));
    cdn.fail("/1080.mp4", [Fault::Cut(usize::MAX), stall]);
    let mut h = harness_with("apart-changed", site.registered()).await;
    let ep = add_clip(&h, &cdn, Quality::Best).await;
    while cdn.hits("/1080.mp4").len() < 2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    h.engine.send(Command::Pause(Target::All));
    h.status("the pause", ep, |s| *s == Status::Paused).await;
    site.answer(only(second));
    h.engine.send(Command::Resume(Target::All));
    h.until("the restart", |e| {
        matches!(
            e,
            Event::Notice {
                notice: Notice::Restarted,
                ..
            }
        )
    })
    .await;
    let output = h.done(ep).await;
    assert_eq!(std::fs::read(&output).unwrap().len(), PICTURE);
    let ranges = sent(&cdn, "/1080.mp4");
    assert_eq!(ranges[2], "bytes=0-99999", "from the start: {ranges:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn the_disk_must_hold_both_files_and_the_joined_one() {
    let cdn = FakeCdn::start().await;
    let site = Site::default();
    site.answer(only(put_apart(&cdn)));
    let tools = scratch("apart-full-tools");
    let ffmpeg = fake_ffmpeg(&tools, true).await;
    // Room for both, and not for the MP4 made of them.
    let headroom = 256 << 20;
    let free = headroom + (PICTURE + SOUND) as u64 + 1000;
    let mut h = harness_with("apart-full", |c| {
        c.ffmpeg = Some(ffmpeg);
        disk_with(free)(c);
        site.registered()(c);
    })
    .await;
    let ep = add_clip(&h, &cdn, Quality::Best).await;
    let error = h.failed(ep).await;
    assert!(error.contains("not enough disk space"), "{error}");
    std::fs::remove_dir_all(&tools).ok();
}

#[tokio::test]
async fn sound_on_the_local_network_is_refused_like_the_picture() {
    let cdn = FakeCdn::start().await;
    let site = Site::default();
    let mut apart = put_apart(&cdn);
    for p in &mut apart.pictures {
        p.url = Url::parse("https://cdn.example/1080.mp4").unwrap();
    }
    site.answer(only(apart));
    let mut h = harness_with("apart-ssrf", site.registered()).await;
    let page = Url::parse("https://site.example/watch").unwrap();
    let found = h.engine.discover(&page, None).await.unwrap();
    let job = found.into_job(page, h.out());
    h.engine.add(job).await.unwrap();
    let ep = h.engine.snapshot().await.unwrap()[0].episodes[0].id;
    let error = h.failed(ep).await;
    assert!(error.contains("local network"), "{error}");
    assert!(cdn.hits("/sound.m4a").is_empty());
}

#[tokio::test]
async fn discover_then_add_names_the_file_from_the_link() {
    let cdn = FakeCdn::start().await;
    cdn.serve("/drama/ep07/index.m3u8", playlist("s", 1, false));
    cdn.serve("/drama/ep07/s000.ts", "x");
    let mut h = harness("discover").await;
    let url = cdn.url("/drama/ep07/index.m3u8");

    let found = h.engine.discover(&url, None).await.unwrap();
    assert_eq!(found.resolver, "direct");
    assert_eq!(found.found.title, "ep07");
    assert!(
        h.engine
            .discover(&cdn.url("/drama/page"), None)
            .await
            .is_err(),
        "a web page needs a site resolver"
    );

    let id = h
        .engine
        .add(found.into_job(url.clone(), h.out()))
        .await
        .unwrap();
    let ep = h.engine.snapshot().await.unwrap()[0].episodes[0].id;
    let output = h.done(ep).await;
    // One video: no folder of its own (`paths::SINGLE_TEMPLATE`).
    assert_eq!(output, h.out().join("ep07.ts"));
    let job = &h.engine.snapshot().await.unwrap()[0];
    assert_eq!(job.id, id);
    assert!(!job.source.contains('?'));
}

/// A page that shows its player only to someone signed in is read again
/// with the user's cookies for it; the video itself never gets them.
#[tokio::test]
async fn a_page_for_members_is_read_with_the_cookies_for_its_site() {
    let cdn = FakeCdn::start().await;
    cdn.serve_signed_in(
        "/members/7",
        "sid=abc",
        "<html><title>Members only</title><video src=\"/v/clip.mp4\"></video></html>",
        "<html><title>Sign in</title><p>Sign in to watch.</p></html>",
    );
    cdn.serve("/v/clip.mp4", b"\0\0\0\x18ftypisom-video".to_vec());
    let jar_dir = scratch("members-jar");
    let file = jar_dir.join("cookies.txt");
    std::fs::write(&file, "127.0.0.1\tFALSE\t/\tFALSE\t0\tsid\tabc\n").unwrap();
    let jar = reelgene_core::cookies::CookieJar::new(
        jar_dir.join("cookies.sealed"),
        Box::new(reelgene_core::cookies::Plain),
    );
    jar.import(&file, reelgene_core::cookies::now()).unwrap();
    let mut h = harness_with("members", |cfg| cfg.cookies = Some(jar)).await;
    let page = cdn.url("/members/7");

    let found = h.engine.discover(&page, None).await.unwrap();
    assert_eq!(found.resolver, "page");
    assert_eq!(found.found.title, "Members only");
    assert_eq!(found.found.spec["signed_in"], true);
    assert!(
        !found.found.spec.to_string().contains("abc"),
        "never stored"
    );
    h.engine
        .add(found.into_job(page.clone(), h.out()))
        .await
        .unwrap();
    let ep = h.engine.snapshot().await.unwrap()[0].episodes[0].id;
    let output = h.done(ep).await;
    assert_eq!(output, h.out().join("Members only.mp4"));

    let cookie = |path: &str| -> Vec<Option<String>> {
        cdn.hits(path)
            .into_iter()
            .map(|h| h.headers.get("cookie").cloned())
            .collect()
    };
    // Without, with (finding it), with again (before downloading it).
    let page_cookies = cookie("/members/7");
    assert_eq!(page_cookies[0], None);
    assert!(
        page_cookies[1..]
            .iter()
            .all(|c| c.as_deref() == Some("sid=abc"))
    );
    assert!(cookie("/v/clip.mp4").iter().all(Option::is_none));
    std::fs::remove_dir_all(&jar_dir).ok();
}

const ERROR_PAGE: &str = "<!DOCTYPE html><html><body><h1>403 Forbidden</h1></body></html>";

#[tokio::test]
async fn a_web_page_instead_of_a_segment_is_refused_after_fresh_links() {
    let cdn = FakeCdn::start().await;
    cdn.serve("/index.m3u8", playlist("seg", 2, false));
    cdn.serve("/seg000.ts", vec![0x47u8; 188]);
    // Some CDNs answer an expired signature with an error page and status 200.
    cdn.serve("/seg001.ts", ERROR_PAGE);
    let mut h = harness("not-media").await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;

    let error = h.failed(ep).await;
    assert!(error.contains("web page instead of video"), "{error}");
    assert_eq!(
        cdn.hits("/index.m3u8").len(),
        4,
        "resolved again three times first"
    );
    assert!(
        !h.out().join("Test Drama").exists(),
        "nothing saved from it"
    );
}

/// A picture's link may name no format, or another; its bytes do.
#[tokio::test]
async fn a_picture_is_named_by_its_bytes_not_its_link() {
    let cdn = FakeCdn::start().await;
    let jpeg = b"\xFF\xD8\xFF\xE0\0\x10JFIF\0\x01picture".to_vec();
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\x01".to_vec();
    let other = b"\0\x01\x02 neither a picture nor a page".to_vec();
    cdn.serve("/image", jpeg.clone());
    cdn.serve("/clip.mp4", png.clone());
    cdn.serve("/photo.webp", other.clone());
    let mut h = harness("pictures").await;
    let folder = h.out().join("Test Drama");
    for (path, saved, bytes) in [
        ("/image", "01 ep01.jpg", jpeg),
        ("/clip.mp4", "01 ep01.png", png),
        // Not one by its bytes: the link's own picture extension stays.
        ("/photo.webp", "01 ep01.webp", other),
    ] {
        let url = cdn.url(path);
        let ep = h.add(&url, &url).await;
        let output = h.done(ep).await;
        assert_eq!(output, folder.join(saved), "{path}");
        assert_eq!(std::fs::read(output).unwrap(), bytes, "{path}");
    }
}

#[tokio::test]
async fn a_web_page_instead_of_a_file_is_not_saved_as_video() {
    let cdn = FakeCdn::start().await;
    cdn.serve("/movie.mp4", ERROR_PAGE);
    let mut h = harness("not-media-file").await;
    let url = cdn.url("/movie.mp4");
    let ep = h.add(&url, &url).await;

    let error = h.failed(ep).await;
    assert!(error.contains("web page instead of video"), "{error}");
    assert!(!h.out().join("Test Drama").exists());
}

/// A TS packet starting a video PES at `pts` (90 kHz).
fn pes_packet(pts: u64) -> Vec<u8> {
    let mut p = vec![0x47, 0x41, 0x00, 0x10, 0, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 5];
    p.extend([
        0x21 | ((pts >> 29) & 0x0E) as u8,
        (pts >> 22) as u8,
        (((pts >> 14) & 0xFE) | 1) as u8,
        (pts >> 7) as u8,
        (((pts << 1) & 0xFE) | 1) as u8,
    ]);
    p.resize(188, 0xFF);
    p
}

#[tokio::test]
async fn a_file_far_shorter_than_its_playlist_is_flagged() {
    let cdn = FakeCdn::start().await;
    // Three 4-second segments on paper; the video inside spans one second.
    cdn.serve("/index.m3u8", playlist("seg", 3, false));
    cdn.serve("/seg000.ts", pes_packet(90_000));
    cdn.serve("/seg001.ts", pes_packet(135_000));
    cdn.serve("/seg002.ts", pes_packet(180_000));
    let mut h = harness("short").await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;

    let notice = h
        .until("the duration notice", |e| {
            matches!(
                e,
                Event::Notice {
                    notice: Notice::ShortDuration { .. },
                    ..
                }
            )
        })
        .await;
    let Event::Notice {
        notice: Notice::ShortDuration { expected, actual },
        ..
    } = notice
    else {
        unreachable!()
    };
    assert_eq!((expected, actual), (12.0, 1.0));
    h.done(ep).await; // flagged, still saved
}

/// Pretend the download folder's disk has this many bytes free.
fn disk_with(free: u64) -> impl FnOnce(&mut EngineConfig) {
    move |c| c.free_space = std::sync::Arc::new(move |_: &Path| Ok(free))
}

#[tokio::test]
async fn a_playlist_too_big_for_the_disk_stops_after_a_few_segments() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, 12, 0);
    let mut h = harness_with("full-hls", disk_with(1_000_000)).await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;

    let error = h.failed(ep).await;
    assert!(error.contains("not enough disk space"), "{error}");
    assert!(error.contains("1 MB free"), "{error}");
    // The estimate needs a few real segment sizes, not the whole episode.
    assert_eq!(seg_hits(&cdn, 2), 1);
    assert_eq!(seg_hits(&cdn, 11), 0, "stopped long before the end");
}

#[tokio::test]
async fn a_file_too_big_for_the_disk_is_refused_before_its_body() {
    let cdn = FakeCdn::start().await;
    cdn.serve("/movie.mp4", vec![7u8; 300_000]);
    let mut h = harness_with("full-file", disk_with(1_000)).await;
    let url = cdn.url("/movie.mp4");
    let ep = h.add(&url, &url).await;

    let error = h.failed(ep).await;
    assert!(error.contains("not enough disk space"), "{error}");
    let part = std::fs::read_dir(h.out().join(".reelgene"))
        .unwrap()
        .flatten()
        .map(|d| d.path().join("download.part"))
        .find(|p| p.exists())
        .unwrap();
    assert!(
        std::fs::metadata(part).unwrap().len() < 300_000,
        "stopped once the size was known, not after the body"
    );
}

#[tokio::test]
async fn a_file_of_unknown_size_stops_before_the_disk_is_full() {
    let cdn = FakeCdn::start().await;
    let size = 80 << 20;
    cdn.route(
        "/movie.mp4",
        support::Route {
            body: vec![7u8; size],
            etag: None,
            ranges: false,
            faults: [Fault::Unsized].into(),
            signed_out: None,
        },
    );
    // Room when it starts; another program fills the disk meanwhile.
    let looks = std::sync::atomic::AtomicUsize::new(0);
    let mut h = harness_with("full-unsized", |c| {
        c.free_space = std::sync::Arc::new(move |_: &Path| {
            let first = looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
            Ok(if first { 1 << 40 } else { 1_000 })
        })
    })
    .await;
    let url = cdn.url("/movie.mp4");
    let ep = h.add(&url, &url).await;
    let error = h.failed(ep).await;
    assert!(error.contains("not enough disk space"), "{error}");
}

#[tokio::test]
async fn outside_the_download_hours_nothing_starts_until_released() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, SEGMENTS, 0);
    let mut h = harness_with("held", |c| c.held = true).await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;

    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        cdn.hits("/index.m3u8").is_empty(),
        "held: not even resolved"
    );

    h.engine.send(Command::Hold(false));
    let output = h.done(ep).await;
    assert_eq!(std::fs::read(output).unwrap(), expected(SEGMENTS, 0));
}

#[tokio::test]
async fn a_queue_the_user_stopped_stays_stopped_when_the_hours_come() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, SEGMENTS, 0);
    let h = harness_with("held-stopped", |c| {
        c.held = true;
        c.autostart = false;
    })
    .await;
    let url = cdn.url("/index.m3u8");
    h.add(&url, &url).await;

    h.engine.send(Command::Hold(false));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(cdn.hits("/index.m3u8").is_empty(), "release is not Start");
}

/// A stand-in yt-dlp: lists a two-part series or one clip, points every
/// video at `media`, refuses links with "drm" in them, asks to sign in for
/// links with "agegate" unless given cookies with `SID` in them (then adds a
/// renewed one, as sites do, and keeps a copy in `seen-cookies.txt`), and
/// logs its arguments to `args.log`. It does not know links that start with a
/// language, nor any with "article" in them (says so) or "embed" (guesses,
/// and takes the page's player for its video, as the real one does). With an
/// `answer.json` beside it, that is what it says of a video instead.
#[cfg(unix)]
fn fake_ytdlp(dir: &Path, media: &Url) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("yt-dlp");
    let log = dir.join("args.log");
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
printf '%s %s\n' "$http_proxy" "$https_proxy" >> '{log}.proxy'
for a; do url=$a; done
case "$url" in
  *article*) echo "ERROR: Unsupported URL: $url" >&2; exit 1 ;;
  */zh-Hans/*|*embed*)
    echo '{{"extractor_key":"Generic","title":"Clip - Site","ext":"html","protocol":"https","url":"https://site.example/player.html?v=1"}}'
    exit ;;
esac
case "$url" in *drm*) echo 'ERROR: [x] This video is DRM protected' >&2; exit 1;; esac
case "$url" in *agegate*)
  cookies=; prev=
  for a; do [ "$prev" = --cookies ] && cookies=$a; prev=$a; done
  if [ -z "$cookies" ] || ! grep -q SID "$cookies"; then
    echo 'ERROR: [x] 1: Sign in to confirm your age. Use --cookies-from-browser or --cookies for the authentication.' >&2
    exit 1
  fi
  printf '.site.example\tTRUE\t/\tTRUE\t0\tRENEWED\tyes\n' >> "$cookies"
  cp "$cookies" '{seen}' ;;
esac
case "$*" in
  *--flat-playlist*)
    case "$url" in
      *series*) echo '{{"_type":"playlist","title":"Show","entries":[{{"url":"https://site.example/ep1","title":"One"}},{{"url":"not-a-link"}},{{"url":"https://site.example/ep2"}}]}}' ;;
      *) echo '{{"title":"Clip"}}' ;;
    esac ;;
  *) cat '{answer}' 2>/dev/null ||
     echo '{{"protocol":"http","url":"{media}","http_headers":{{"Referer":"https://site.example/"}}}}' ;;
esac
"#,
        answer = dir.join("answer.json").display(),
        log = log.display(),
        seen = dir.join("seen-cookies.txt").display()
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
async fn add_found(h: &Harness, page: &Url) -> EpisodeId {
    let found = h.engine.discover(page, None).await.unwrap();
    let id = h
        .engine
        .add(found.into_job(page.clone(), h.out()))
        .await
        .unwrap();
    let jobs = h.engine.snapshot().await.unwrap();
    jobs.into_iter().find(|j| j.id == id).unwrap().episodes[0].id
}

#[cfg(unix)]
fn with_ytdlp(tool: YtDlpTool) -> impl FnOnce(&mut EngineConfig) {
    use reelgene_core::resolver::ytdlp::{ID, YtDlp};
    move |c| {
        c.registry.add(Box::new(YtDlp::new(tool)));
        c.registry.add_fallback(ID);
    }
}

/// yt-dlp's releases as the tests see them: the fake CDN serves files and
/// their `SHA2-256SUMS` under /release/, signed by a key made for the test.
#[cfg(unix)]
fn publish(cdn: &FakeCdn, key: &TestKey, files: &[(&str, Vec<u8>)], created: u32) {
    use aws_lc_rs::digest;
    let sums: String = files
        .iter()
        .map(|(name, body)| {
            let sha = hex::encode(digest::digest(&digest::SHA256, body));
            format!("{sha}  {name}\n")
        })
        .collect();
    let sig = key.sign_with(
        sums.as_bytes(),
        Sig {
            created,
            issuer: Some(key.fingerprint),
            ..Sig::default()
        },
    );
    cdn.serve("/release/SHA2-256SUMS", sums);
    cdn.serve("/release/SHA2-256SUMS.sig", sig);
    for (name, body) in files {
        cdn.serve(&format!("/release/{name}"), body.clone());
    }
}

/// yt-dlp found at `configured` (else in `dir/tools`), checked against the
/// releases `publish` makes with `key`.
#[cfg(unix)]
fn release_tool(
    cdn: &FakeCdn,
    key: &TestKey,
    dir: &Path,
    configured: Option<PathBuf>,
) -> YtDlpTool {
    let mut c = YtDlpConfig::new(configured, dir.join("tools"), dir.join("checked.json"));
    c.key = Ok(reelgene_core::pgp::PublicKey::parse(&key.public).unwrap());
    c.source = cdn.url("/release/");
    YtDlpTool::new(c)
}

/// A fake yt-dlp that is the official one, as far as `release_tool` knows.
#[cfg(unix)]
fn official_ytdlp(cdn: &FakeCdn, dir: &Path, media: &Url) -> YtDlpTool {
    let key = TestKey::new();
    let path = fake_ytdlp(dir, media);
    publish(
        cdn,
        &key,
        &[("yt-dlp", std::fs::read(&path).unwrap())],
        1_000,
    );
    release_tool(cdn, &key, dir, Some(path))
}

#[cfg(unix)]
#[tokio::test]
async fn yt_dlp_goes_out_the_way_the_settings_say() {
    use reelgene_core::http::Proxy;
    let cdn = FakeCdn::start().await;
    let page = Url::parse("https://site.example/clip").unwrap();
    for (name, proxy) in [("via", "http://me:secret@127.0.0.1:9"), ("direct", "none")] {
        let dir = scratch(&format!("ytdlp-{name}"));
        let path = fake_ytdlp(&dir, &cdn.url("/clip.mp4"));
        let mut tool = YtDlpConfig::new(Some(path), dir.clone(), dir.join("record.json"));
        tool.allow_unofficial = true;
        let h = harness_with(&format!("ytdlp-proxy-{name}"), |cfg| {
            cfg.http.proxy = proxy.parse::<Proxy>().unwrap();
            with_ytdlp(YtDlpTool::new(tool))(cfg);
        })
        .await;
        h.engine.discover(&page, Some("yt-dlp")).await.unwrap();
        let args = std::fs::read_to_string(dir.join("args.log")).unwrap();
        let used = std::fs::read_to_string(dir.join("args.log.proxy")).unwrap();
        if name == "via" {
            assert_eq!(used.trim(), format!("{proxy}/ {proxy}/"));
            assert!(
                !args.contains("secret"),
                "arguments are for all to see: {args}"
            );
        } else {
            assert!(args.contains("--proxy  --"), "an empty one is none: {args}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_page_nobody_claims_goes_to_yt_dlp_and_downloads_with_the_engine() {
    let cdn = FakeCdn::start().await;
    let data: Vec<u8> = (0..50_000u32).map(|i| (i % 7) as u8).collect();
    cdn.serve("/clip.mp4", data.clone());
    let dir = scratch("ytdlp-tool");
    let tool = official_ytdlp(&cdn, &dir, &cdn.url("/clip.mp4"));
    let mut h = harness_with("ytdlp", with_ytdlp(tool)).await;

    let series = Url::parse("https://site.example/series/9").unwrap();
    let found = h.engine.discover(&series, None).await.unwrap();
    assert_eq!(found.resolver, "yt-dlp");
    assert_eq!(found.found.title, "Show");
    let titles: Vec<_> = found
        .found
        .episodes
        .iter()
        .map(|e| e.title.as_str())
        .collect();
    assert_eq!(
        titles,
        ["One", "Show #2"],
        "an entry without a link is left out"
    );
    assert!(
        h.engine.claims(&series).is_none(),
        "the clipboard never hands a page to yt-dlp"
    );

    // A page on the same (local) server as its video: allowed to follow.
    let page = cdn.url("/watch/1");
    let ep = add_found(&h, &page).await;
    let output = h.done(ep).await;
    assert_eq!(std::fs::read(output).unwrap(), data);
    let hit = &cdn.hits("/clip.mp4")[0];
    assert_eq!(
        hit.headers.get("referer").map(String::as_str),
        Some("https://site.example/"),
        "yt-dlp's headers are sent"
    );

    // What yt-dlp hands back passes the same local-network guard.
    let public = Url::parse("https://site.example/watch/2").unwrap();
    let ep = add_found(&h, &public).await;
    let error = h.failed(ep).await;
    assert!(error.contains("into the local network"), "{error}");

    assert_eq!(
        cdn.hits("/release/SHA2-256SUMS.sig").len(),
        1,
        "checked against the release once, then by its checksum alone"
    );
    let args = std::fs::read_to_string(dir.join("args.log")).unwrap();
    for line in args.lines() {
        assert!(line.starts_with("--ignore-config"), "{line}");
        let link = line.rsplit_once(" -- ").map(|(_, l)| l);
        assert!(
            link.is_some_and(|l| !l.contains(' ')),
            "the link comes after --: {line}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A video of 16 seconds in HLS, as yt-dlp lists it: two pictures and the
/// sound in playlists of their own (`/<track>.m3u8`), all named in a master
/// that is refused.
#[cfg(unix)]
fn put_lists(cdn: &FakeCdn) -> Value {
    let format = |track: &str, more: Value| {
        put_pieces(cdn, "hls", track);
        let mut list = format!("#EXTM3U\n#EXT-X-MAP:URI=\"hls/{track}/init\"\n");
        for i in 0..PIECES {
            list.push_str(&format!("#EXTINF:4.0,\nhls/{track}/{i}\n"));
        }
        list.push_str("#EXT-X-ENDLIST\n");
        let path = format!("/{track}.m3u8");
        cdn.serve(&path, list);
        let mut format = json!({
            "format_id": format!("hls-{track}"),
            "protocol": "m3u8_native",
            "ext": "mp4",
            "url": cdn.url(&path).as_str(),
            "manifest_url": cdn.url("/master.m3u8").as_str(),
            "http_headers": { "Referer": "https://site.example/" },
        });
        let more = more.as_object().unwrap().clone();
        format.as_object_mut().unwrap().extend(more);
        format
    };
    let picture = |height: u32, tbr: f64| {
        let more = json!({
            "height": height, "tbr": tbr, "vcodec": "avc1.64001f", "acodec": "none",
        });
        format(&height.to_string(), more)
    };
    // Neither the codec of the sound nor its bitrate is known.
    let sound = |track: &str, note: &str| {
        let more = json!({ "vcodec": "none", "acodec": null, "format_note": note });
        format(track, more)
    };
    let sounds = [sound("poor", "Main, low"), sound("sound", "Main, high")];
    let (low, high) = (picture(288, 400.0), picture(720, 2_000.0));
    let mut info = high.clone();
    info["formats"] = json!([sounds[0], sounds[1], low, high]);
    cdn.serve(
        "/master.m3u8",
        "#EXTM3U\n\
         #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Main\",DEFAULT=YES,URI=\"poor.m3u8\"\n\
         #EXT-X-STREAM-INF:BANDWIDTH=400000,RESOLUTION=512x288,AUDIO=\"a\"\n288.m3u8\n",
    );
    cdn.fail("/master.m3u8", vec![Fault::Status(403, None); 20]);
    info
}

#[cfg(unix)]
#[tokio::test]
async fn a_master_playlist_yt_dlp_has_read_is_not_asked_for_again() {
    let cdn = FakeCdn::start().await;
    let info = put_lists(&cdn);
    let dir = scratch("ytdlp-master");
    let tool = official_ytdlp(&cdn, &dir, &Url::parse("http://unused.example/").unwrap());
    let answer = |info: &Value| std::fs::write(dir.join("answer.json"), info.to_string()).unwrap();
    answer(&info);
    let mut h = harness_with("ytdlp-master", with_ytdlp(tool)).await;

    let page = cdn.url("/watch/1");
    let found = h.engine.discover(&page, None).await.unwrap();
    let options = h.engine.qualities(&page, &found).await.unwrap();
    let got: Vec<_> = options.iter().map(|o| (o.height, o.size)).collect();
    assert_eq!(
        got,
        [(720, Some(4_000_000)), (288, Some(800_000))],
        "bits a second x 16 s / 8"
    );

    // Its links run out midway: the pieces it has are not fetched again.
    cdn.fail("/hls/720/3", [Fault::Late(Duration::from_millis(500), 403)]);
    let ep = add_found(&h, &page).await;
    let mut notices = Vec::new();
    while notices.len() < 2 {
        let event = h.until("a notice", |e| matches!(e, Event::Notice { .. }));
        if let Event::Notice { notice, .. } = event.await {
            notices.push(notice);
        }
    }
    let [
        Notice::UrlExpired { attempt: 1 },
        Notice::AudioSeparate { path: sound, .. },
    ] = &notices[..]
    else {
        panic!("one renewal, then the sound beside: {notices:?}");
    };
    let output = h.done(ep).await;
    assert_eq!(std::fs::read(&output).unwrap(), joined("720"));
    assert_eq!(std::fs::read(sound).unwrap(), joined("sound"));
    assert_eq!(cdn.hits("/hls/720/0").len(), 1, "the same encode as before");
    assert!(cdn.hits("/hls/288/0").is_empty());
    for path in ["/720.m3u8", "/hls/720/0", "/hls/sound/0"] {
        let hit = &cdn.hits(path)[0];
        assert_eq!(hit.headers["referer"], "https://site.example/", "{path}");
    }
    assert!(cdn.hits("/master.m3u8").is_empty());

    // Two languages: only the master says which is the usual, so it is asked.
    let mut dubbed = info.clone();
    dubbed["formats"][0]["language"] = json!("fr");
    answer(&dubbed);
    let ep = add_found(&h, &cdn.url("/watch/2")).await;
    let error = h.failed(ep).await;
    assert!(error.contains("403"), "{error}");
    assert!(!cdn.hits("/master.m3u8").is_empty());

    // A public page's playlists may not be on the local network.
    let mut public = info;
    let master = "https://cdn.example/master.m3u8";
    for f in public["formats"].as_array_mut().unwrap() {
        f["manifest_url"] = json!(master);
    }
    public["manifest_url"] = json!(master);
    answer(&public);
    let asked = cdn.hits("/720.m3u8").len();
    let page = Url::parse("https://site.example/watch/3").unwrap();
    let ep = add_found(&h, &page).await;
    let error = h.failed(ep).await;
    assert!(error.contains("into the local network"), "{error}");
    assert_eq!(cdn.hits("/720.m3u8").len(), asked);
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[tokio::test]
async fn a_language_in_a_link_does_not_hide_a_site_yt_dlp_knows() {
    let cdn = FakeCdn::start().await;
    let data = vec![7u8; 50_000];
    cdn.serve("/clip.mp4", data.clone());
    let dir = scratch("ytdlp-language");
    let tool = official_ytdlp(&cdn, &dir, &cdn.url("/clip.mp4"));
    let mut h = harness_with("ytdlp-language", with_ytdlp(tool)).await;

    let series = Url::parse("https://site.example/zh-Hans/series/9?p=2").unwrap();
    let found = h.engine.discover(&series, None).await.unwrap().found;
    assert_eq!((found.title.as_str(), found.episodes.len()), ("Show", 2));
    assert_eq!(
        found.spec["url"], "https://site.example/series/9?p=2",
        "asked for at once from now on"
    );

    // One queued before this was known: its recipe still has the language.
    let page = cdn.url("/zh-Hans/watch/1");
    let mut found = h.engine.discover(&page, None).await.unwrap();
    assert_eq!(found.found.title, "Clip");
    found.found.spec = serde_json::json!({ "url": page.as_str() });
    let job = found.into_job(page.clone(), h.out());
    let id = h.engine.add(job).await.unwrap();
    let jobs = h.engine.snapshot().await.unwrap();
    let ep = jobs.iter().find(|j| j.id == id).unwrap().episodes[0].id;
    let output = h.done(ep).await;
    assert_eq!(std::fs::read(output).unwrap(), data);

    // The site known, its reason is the one to tell.
    for (path, kind) in [
        ("zh-Hans/drm/1", FailureKind::Drm),
        ("zh-Hans/agegate/1", FailureKind::SignIn),
        ("zh-Hans/article/1", FailureKind::NoVideo),
    ] {
        let page = Url::parse(&format!("https://site.example/{path}")).unwrap();
        let e = h.engine.discover(&page, None).await.unwrap_err();
        assert_eq!(e.kind(), kind, "{path}: {e}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[tokio::test]
async fn a_player_page_yt_dlp_takes_for_a_video_is_not_queued() {
    let cdn = FakeCdn::start().await;
    let dir = scratch("ytdlp-embed");
    let tool = official_ytdlp(&cdn, &dir, &Url::parse("http://unused.example/").unwrap());
    let h = harness_with("ytdlp-embed", with_ytdlp(tool)).await;
    for path in ["embed/1", "en/embed/1", "article/1"] {
        let page = Url::parse(&format!("https://site.example/{path}")).unwrap();
        let e = h.engine.discover(&page, None).await.unwrap_err();
        assert_eq!(e.kind(), FailureKind::NoVideo, "{path}: {e}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[tokio::test]
async fn yt_dlp_saying_drm_is_refused_like_any_drm() {
    let cdn = FakeCdn::start().await;
    let dir = scratch("ytdlp-drm");
    let tool = official_ytdlp(&cdn, &dir, &Url::parse("http://unused.example/").unwrap());
    let h = harness_with("ytdlp-drm", with_ytdlp(tool)).await;
    let page = Url::parse("https://site.example/drm/1").unwrap();
    let e = h.engine.discover(&page, None).await.unwrap_err();
    assert!(e.to_string().contains("DRM"), "{e}");
    assert!(matches!(e, reelgene_core::Error::Drm(_)));
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[tokio::test]
async fn cookies_go_to_yt_dlp_only_when_it_asks_to_sign_in_and_renewals_are_kept() {
    use reelgene_core::cookies::{CookieJar, Plain};
    let cdn = FakeCdn::start().await;
    let dir = scratch("ytdlp-cookies");
    let tool = official_ytdlp(&cdn, &dir, &Url::parse("http://unused.example/").unwrap());
    let h = harness_with("ytdlp-cookies", with_ytdlp(tool.clone())).await;
    let gated = Url::parse("https://site.example/agegate/1").unwrap();

    let e = h
        .engine
        .discover(&gated, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("Sign in to confirm your age"),
        "yt-dlp's reason: {e}"
    );
    assert!(e.contains("import a cookies.txt"), "and what to do: {e}");

    let exported = dir.join("cookies.txt");
    std::fs::write(
        &exported,
        "# Netscape HTTP Cookie File\n.site.example\tTRUE\t/\tTRUE\t0\tSID\tsecret\n",
    )
    .unwrap();
    let jar = CookieJar::new(dir.join("data/cookies.sealed"), Box::new(Plain));
    jar.import(&exported, 1).unwrap();
    tool.configure(YtDlpConfig {
        cookies: Some(jar.clone()),
        ..tool.config()
    });

    let page = Url::parse("https://site.example/watch/1").unwrap();
    h.engine.discover(&page, None).await.unwrap();
    let found = h.engine.discover(&gated, None).await.unwrap();
    assert_eq!(found.found.title, "Clip");
    let args = std::fs::read_to_string(dir.join("args.log")).unwrap();
    let with: Vec<_> = args.lines().filter(|l| l.contains("--cookies")).collect();
    assert_eq!(
        with.len(),
        1,
        "once, on the retry after a sign-in request: {args}"
    );
    assert!(with[0].contains("agegate"), "{args}");
    let seen = std::fs::read_to_string(dir.join("seen-cookies.txt")).unwrap();
    assert!(seen.contains("\tSID\tsecret"), "{seen}");

    let kept = jar.summary(2).unwrap().unwrap();
    assert_eq!(kept.cookies, 2, "what the site renewed is kept");
    let left: Vec<_> = std::fs::read_dir(dir.join("data"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, ["cookies.sealed"], "the lent copy is gone");

    // Other failures never bring the cookies out.
    let drm = Url::parse("https://site.example/drm/1").unwrap();
    h.engine.discover(&drm, None).await.unwrap_err();
    let args = std::fs::read_to_string(dir.join("args.log")).unwrap();
    assert_eq!(args.matches("--cookies").count(), 1, "{args}");

    // Cookies the site no longer takes: said so.
    jar.remove().unwrap();
    std::fs::write(
        &exported,
        "# Netscape HTTP Cookie File\n.site.example\tTRUE\t/\tTRUE\t0\tOTHER\tx\n",
    )
    .unwrap();
    jar.import(&exported, 1).unwrap();
    let e = h
        .engine
        .discover(&gated, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("even with the imported cookies"), "{e}");
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_yt_dlp_downloaded_by_hand_is_imported_only_if_official_and_for_here() {
    use reelgene_core::http::Http;
    use reelgene_core::tools::Status;
    let cdn = FakeCdn::start().await;
    let dir = scratch("ytdlp-import");
    let key = TestKey::new();
    publish(
        &cdn,
        &key,
        &[
            ("yt-dlp", b"official, runs with python".to_vec()),
            ("yt-dlp_macos", b"official, for macOS".to_vec()),
        ],
        1_000,
    );
    let tool = release_tool(&cdn, &key, &dir, None);
    let http = Http::new(Default::default()).unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let put = |name: &str, body: &[u8]| {
        let p = dir.join("downloads").join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, body).unwrap();
        p
    };

    let changed = put("yt-dlp", b"someone changed this");
    let e = tool.import(&changed, &http, &cancel).await.unwrap_err();
    assert!(e.to_string().contains("not the latest official"), "{e}");
    assert!(!dir.join("tools").exists(), "nothing was put anywhere");

    let mac = put("yt-dlp_macos", b"official, for macOS");
    let e = tool.import(&mac, &http, &cancel).await.unwrap_err();
    assert!(e.to_string().contains("for another system"), "{e}");

    let good = put("yt-dlp (1)", b"official, runs with python");
    let (path, v) = tool.import(&good, &http, &cancel).await.unwrap();
    assert_eq!(path, dir.join("tools").join("yt-dlp"));
    assert_eq!(v.file, "yt-dlp");
    assert!(matches!(tool.status(), Status::Official { .. }));
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[tokio::test]
async fn a_yt_dlp_not_in_the_signed_release_never_runs_unless_allowed() {
    let cdn = FakeCdn::start().await;
    let dir = scratch("ytdlp-unofficial");
    let key = TestKey::new();
    let path = fake_ytdlp(&dir, &Url::parse("http://unused.example/").unwrap());
    publish(&cdn, &key, &[("yt-dlp", b"the real one".to_vec())], 1_000);
    let tool = release_tool(&cdn, &key, &dir, Some(path));
    let h = harness_with("ytdlp-unofficial", with_ytdlp(tool.clone())).await;
    let page = Url::parse("https://site.example/watch/1").unwrap();

    let e = h
        .engine
        .discover(&page, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("not verified"), "{e}");
    assert!(!dir.join("args.log").exists(), "it never ran");

    // The user's word, in settings, and it runs.
    tool.configure(YtDlpConfig {
        allow_unofficial: true,
        ..tool.config()
    });
    h.engine.discover(&page, None).await.unwrap();
    assert!(dir.join("args.log").exists());
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[tokio::test]
async fn yt_dlp_is_fetched_checked_and_put_in_place() {
    use reelgene_core::http::Http;
    use std::os::unix::fs::PermissionsExt;
    let cdn = FakeCdn::start().await;
    let data: Vec<u8> = (0..20_000u32).map(|i| (i % 11) as u8).collect();
    cdn.serve("/clip.mp4", data.clone());
    let dir = scratch("ytdlp-install");
    let made = fake_ytdlp(&dir, &cdn.url("/clip.mp4"));
    let script = std::fs::read(&made).unwrap();
    std::fs::remove_file(&made).unwrap();
    let file = reelgene_core::tools::release_file().unwrap();
    let key = TestKey::new();
    let http = Http::new(HttpConfig::default()).unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let tool = release_tool(&cdn, &key, &dir, None);
    let installed = dir.join("tools").join("yt-dlp");

    // A file that is not what the release signed is not installed.
    publish(&cdn, &key, &[(file, b"something else".to_vec())], 1_000);
    cdn.serve(&format!("/release/{file}"), script.clone());
    let e = tool.install(&http, &cancel).await.unwrap_err().to_string();
    assert!(e.contains("not the one yt-dlp signed"), "{e}");
    assert!(!installed.exists());
    assert!(!dir.join("tools").join("yt-dlp.part").exists());

    // Nor anything from a list signed by another key.
    publish(&cdn, &TestKey::new(), &[(file, script.clone())], 1_000);
    let e = tool.install(&http, &cancel).await.unwrap_err().to_string();
    assert!(e.contains("not signed by its key"), "{e}");
    assert!(!installed.exists());

    publish(&cdn, &key, &[(file, script.clone())], 2_000);
    let (path, v) = tool.install(&http, &cancel).await.unwrap();
    assert_eq!(path, installed);
    assert_eq!(v.file, file);
    assert_eq!(std::fs::read(&path).unwrap(), script);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);

    // Fetched while the engine runs, and used at once.
    let mut h = harness_with("ytdlp-install", with_ytdlp(tool.clone())).await;
    let ep = add_found(&h, &cdn.url("/watch/1")).await;
    let output = h.done(ep).await;
    assert_eq!(std::fs::read(output).unwrap(), data);

    // An older list, though signed, would bring back an older build.
    publish(&cdn, &key, &[(file, script.clone())], 1_500);
    let e = tool.check(&http, &cancel).await.unwrap_err().to_string();
    assert!(e.contains("older than the one checked before"), "{e}");

    // A changed file is checked again, and fails.
    std::fs::write(&installed, [script.as_slice(), b"\n# changed"].concat()).unwrap();
    publish(&cdn, &key, &[(file, script)], 3_000);
    let e = h
        .engine
        .discover(&cdn.url("/watch/2"), None)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("not verified"), "{e}");
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn pacing_runs_one_item_per_site_with_a_pause_between() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, SEGMENTS, 0);
    cdn.serve("/second.m3u8", playlist("seg", SEGMENTS, true));
    let mut h = harness_with("pace", |c| c.pace = Some([1, 1])).await;
    let (a, b) = (cdn.url("/index.m3u8"), cdn.url("/second.m3u8"));
    let first = h.add(&a, &a).await;
    let second = h.add(&b, &b).await;

    let mut done_at = None;
    let started = h
        .until("the second item to start", |e| {
            match e {
                Event::Status { episode, status: Status::Done { .. }, .. } if *episode == first => {
                    done_at = Some(std::time::Instant::now());
                }
                _ => {}
            }
            matches!(e, Event::Status { episode, status: Status::Resolving, .. } if *episode == second)
        })
        .await;
    drop(started);
    let done_at = done_at.expect("one item at a time: the first ended before the second began");
    let gap = done_at.elapsed();
    assert!(gap >= Duration::from_millis(900), "paused {gap:?}");
    h.done(second).await;
}

#[tokio::test]
async fn a_page_naming_its_video_is_downloaded_without_any_site_resolver() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, SEGMENTS, 0);
    cdn.serve(
        "/watch/7",
        r#"<html><head><title>Episode Seven</title></head><body>
           <video preload="metadata"><source src="/index.m3u8" type="application/x-mpegURL"></video>
           </body></html>"#,
    );
    let mut h = harness("page").await;
    let page = cdn.url("/watch/7");
    assert!(
        h.engine.claims(&page).is_none(),
        "pages are never claimed off the clipboard"
    );
    let found = h.engine.discover(&page, None).await.unwrap();
    assert_eq!(found.resolver, "page");
    assert_eq!(found.found.title, "Episode Seven");
    let id = h
        .engine
        .add(found.into_job(page.clone(), h.out()))
        .await
        .unwrap();
    let ep = h
        .engine
        .snapshot()
        .await
        .unwrap()
        .into_iter()
        .find(|j| j.id == id)
        .unwrap()
        .episodes[0]
        .id;
    let output = h.done(ep).await;
    assert_eq!(std::fs::read(output).unwrap(), expected(SEGMENTS, 0));
    assert_eq!(
        cdn.hits("/watch/7").len(),
        2,
        "read once to list, once more for a fresh link"
    );
}

#[tokio::test]
async fn a_video_named_only_in_scripts_is_found_and_its_adverts_left_out() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, SEGMENTS, 0);
    // Another version of it: a master naming the same playlist.
    cdn.serve(
        "/master.m3u8",
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=1280x720\nindex.m3u8\n",
    );
    cdn.serve("/ads/pre.m3u8", playlist("seg", 1, false));
    cdn.serve("/p/hover.m3u8", playlist("seg", 2, false));
    let base = cdn.url("/").to_string();
    let escaped = base.replace('/', "\\/");
    cdn.serve(
        "/watch/8",
        format!(
            r#"<html><head><title>Episode Eight</title></head><body><div id="player"></div>
               <script>var cfg = {{"pre":"{escaped}ads\/pre.m3u8",
                 "src":"{escaped}master.m3u8","hover":"{base}p/hover.m3u8",
                 "alt":"{base}index.m3u8?sig=abc&amp;t=1", "old":"{base}gone.m3u8"}};</script>
               </body></html>"#
        ),
    );
    let mut h = harness("page-scripted").await;
    let page = cdn.url("/watch/8");
    let found = h.engine.discover(&page, None).await.unwrap();
    assert_eq!(found.resolver, "page");
    assert_eq!(
        found.found.episodes.len(),
        1,
        "the advert, the preview, the other version and the unreadable one are left out"
    );
    assert_eq!(found.found.title, "Episode Eight");
    let id = h
        .engine
        .add(found.into_job(page.clone(), h.out()))
        .await
        .unwrap();
    let ep = h
        .engine
        .snapshot()
        .await
        .unwrap()
        .into_iter()
        .find(|j| j.id == id)
        .unwrap()
        .episodes[0]
        .id;
    let output = h.done(ep).await;
    assert_eq!(std::fs::read(output).unwrap(), expected(SEGMENTS, 0));
    let hit = &cdn.hits("/ads/pre.m3u8")[0];
    assert_eq!(
        hit.headers.get("referer").map(String::as_str),
        Some(page.as_str()),
        "measured as the player would"
    );
}

#[tokio::test]
async fn a_page_without_a_player_says_so_and_points_at_yt_dlp() {
    let cdn = FakeCdn::start().await;
    cdn.serve("/article", "<html><p>no video here</p></html>");
    let dir = scratch("page-none-tools");
    let missing = YtDlpConfig {
        // Named but absent: PATH is not searched, so one installed here is not found.
        configured: Some(dir.join("no-yt-dlp")),
        ..YtDlpConfig::new(None, dir.join("tools"), dir.join("checked.json"))
    };
    let h = harness_with("page-none", |c| {
        c.registry
            .add(Box::new(reelgene_core::resolver::ytdlp::YtDlp::new(
                YtDlpTool::new(missing),
            )));
        c.registry.add_fallback(reelgene_core::resolver::ytdlp::ID);
    })
    .await;
    let e = h
        .engine
        .discover(&cdn.url("/article"), None)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("found no video on this page"), "{e}");
    assert!(e.contains("with yt-dlp installed"), "{e}");
}

#[tokio::test]
async fn episodes_added_page_by_page_share_their_series_folder() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, SEGMENTS, 0);
    for n in [1, 2] {
        cdn.serve(
            &format!("/watch/{n}"),
            format!(
                r#"<html><head><meta property="og:title" content="《Show》第{n}集"></head>
                   <body><video><source src="/index.m3u8"></video></body></html>"#
            ),
        );
    }
    let mut h = harness("page-series").await;
    let mut outputs = Vec::new();
    for n in [2, 1] {
        let page = cdn.url(&format!("/watch/{n}"));
        let found = h.engine.discover(&page, None).await.unwrap();
        assert_eq!(found.found.title, "Show");
        let id = h
            .engine
            .add(found.into_job(page.clone(), h.out()))
            .await
            .unwrap();
        let ep = h
            .engine
            .snapshot()
            .await
            .unwrap()
            .into_iter()
            .find(|j| j.id == id)
            .unwrap()
            .episodes[0]
            .id;
        outputs.push(h.done(ep).await);
    }
    assert_eq!(
        outputs,
        [
            h.out().join("Show").join("02 第2集.ts"),
            h.out().join("Show").join("01 第1集.ts")
        ]
    );
}

#[tokio::test]
async fn the_qualities_on_offer_come_with_sizes_best_first() {
    let cdn = FakeCdn::start().await;
    cdn.serve(
        "/master.m3u8",
        "#EXTM3U\n\
         #EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360\nv360.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720\nv720a.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=2400000,RESOLUTION=1280x720\nv720b.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=6000000,AVERAGE-BANDWIDTH=4000000,RESOLUTION=1920x1080\nv1080.m3u8\n",
    );
    // Ten four-second segments: forty seconds, in every variant.
    for v in ["v360", "v720a", "v720b", "v1080"] {
        cdn.serve(&format!("/{v}.m3u8"), playlist(v, 10, false));
    }
    let h = harness("qualities").await;
    let url = cdn.url("/master.m3u8");
    let found = h.engine.discover(&url, None).await.unwrap();
    let options = h.engine.qualities(&url, &found).await.unwrap();
    let got: Vec<(u32, u64, Option<u64>)> = options
        .iter()
        .map(|o| (o.height, o.bitrate, o.size))
        .collect();
    assert_eq!(
        got,
        [
            (1080, 4_000_000, Some(20_000_000)),
            (720, 2_400_000, Some(12_000_000)),
            (360, 800_000, Some(4_000_000)),
        ],
        "one per height, the richer 720, the average where given, bytes = bits/s x 40 s / 8"
    );
    assert_eq!(options[1].quality, Quality::Height(720));

    // A playlist of one quality: nothing to choose.
    put_episode(&cdn, 2, 0);
    let single = cdn.url("/index.m3u8");
    let found = h.engine.discover(&single, None).await.unwrap();
    assert!(
        h.engine
            .qualities(&single, &found)
            .await
            .unwrap()
            .is_empty()
    );
}

/// What a video's piece looks like once decrypted: MPEG-TS packets, a sync
/// byte every 188 bytes, the rest made from `seq`.
fn ts_piece(seq: u64) -> Vec<u8> {
    (0..188 * 4)
        .map(|i| match i % 188 {
            0 => 0x47,
            _ => ((i as u64 * 5 + seq * 31) % 251) as u8,
        })
        .collect()
}

fn encrypt_with(iv: &[u8; 16], plain: &[u8]) -> Vec<u8> {
    let mut buf = vec![0u8; plain.len() + 16];
    let n = cbc::Encryptor::<aes::Aes128>::new(&KEY.into(), iv.into())
        .encrypt_padded_b2b::<Pkcs7>(plain, &mut buf)
        .unwrap()
        .len();
    buf.truncate(n);
    buf
}

/// A playlist as a browser's developer tools show it: every link absolute
/// and signed, the key with an IV of its own.
fn put_pasted(cdn: &FakeCdn, iv: &[u8; 16]) -> String {
    cdn.serve("/v/abc/crypt.key", KEY.to_vec());
    let mut text = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-KEY:METHOD=AES-128,URI=\"{}\",IV=0x{}\n\
         #EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-TARGETDURATION:6\n",
        cdn.url("/v/abc/crypt.key?auth_key=1-r-0-aa"),
        hex::encode(iv)
    );
    for i in 0..3u64 {
        cdn.serve(&format!("/v/abc/abc{i}.ts"), encrypt_with(iv, &ts_piece(i)));
        let url = cdn.url(&format!("/v/abc/abc{i}.ts?auth_key=1-r-0-{i}"));
        text.push_str(&format!("#EXTINF:5.000,\n{url}\n"));
    }
    text.push_str("#EXT-X-ENDLIST\n");
    text
}

#[tokio::test]
async fn a_key_that_does_not_fit_fails_early_instead_of_saving_noise() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, 40, 0);
    // Sixteen bytes, but not the key: what a site that scrambles it sends.
    cdn.serve("/key.bin", vec![0x42; 16]);
    let mut h = harness("wrong-key").await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;
    let error = h.failed(ep).await;
    assert!(error.contains("key"), "{error}");
    let fetched: usize = (0..40).map(|i| seg_hits(&cdn, i)).sum();
    assert!(fetched < 40, "one is enough to know, not all {fetched}");
}

#[tokio::test]
async fn a_pasted_playlist_is_checked_then_downloaded_and_decrypted() {
    use reelgene_core::resolver::pasted::{self, Stage};
    let cdn = FakeCdn::start().await;
    let iv = [0x91; 16];
    let text = put_pasted(&cdn, &iv);
    let mut h = harness("pasted").await;
    let cancel = tokio_util::sync::CancellationToken::new();
    let http = h.engine.http().clone();

    let checked = pasted::check(&text, Quality::Best, &[], &http, &cancel)
        .await
        .unwrap();
    assert_eq!(checked.pieces, 3);
    assert_eq!(checked.secs, 15.0);
    assert!(checked.encrypted && checked.ends);

    let wrong = text.replace(&hex::encode(iv), &hex::encode([0u8; 16]));
    let failed = pasted::check(&wrong, Quality::Best, &[], &http, &cancel)
        .await
        .unwrap_err();
    assert_eq!(failed.stage, Stage::Decrypt, "{failed:?}");

    cdn.fail("/v/abc/crypt.key", [Fault::Status(403, None)]);
    let failed = pasted::check(&text, Quality::Best, &[], &http, &cancel)
        .await
        .unwrap_err();
    assert_eq!(failed.stage, Stage::Key);
    assert!(failed.error.to_string().contains("403"), "{}", failed.error);

    let (source, d) = pasted::discovery(&text).unwrap();
    let id = h.engine.add(d.into_job(source, h.out())).await.unwrap();
    let jobs = h.engine.snapshot().await.unwrap();
    let ep = jobs.iter().find(|j| j.id == id).unwrap().episodes[0].id;
    let output = h.done(ep).await;
    assert_eq!(
        output,
        h.out().join("abc.ts"),
        "one video, named after its folder"
    );
    let whole: Vec<u8> = (0..3).flat_map(ts_piece).collect();
    assert_eq!(std::fs::read(&output).unwrap(), whole);
}

#[tokio::test]
async fn a_pasted_playlist_starts_before_the_queue_and_beside_a_long_download() {
    use reelgene_core::resolver::pasted;
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, 2, 0);
    cdn.serve("/later.m3u8", playlist("seg", 2, true));
    // The first download hangs on its first segment for the whole test.
    cdn.fail("/seg000.ts", [Fault::Stall(Duration::from_secs(60))]);
    let text = put_pasted(&cdn, &[0x91; 16]);
    let mut h = harness_with("expiring-first", |cfg| cfg.episodes = 1).await;
    let first = cdn.url("/index.m3u8");
    let running = h.add(&first, &first).await;
    h.status("the first download to start", running, |s| {
        matches!(s, Status::Downloading)
    })
    .await;
    let later = cdn.url("/later.m3u8");
    let queued = h.add(&later, &later).await;

    let (source, d) = pasted::discovery(&text).unwrap();
    let id = h.engine.add(d.into_job(source, h.out())).await.unwrap();
    let jobs = h.engine.snapshot().await.unwrap();
    let pasted = jobs.iter().find(|j| j.id == id).unwrap().episodes[0].id;
    h.done(pasted).await;

    let jobs = h.engine.snapshot().await.unwrap();
    let status = |ep: EpisodeId| {
        jobs.iter()
            .flat_map(|j| &j.episodes)
            .find(|e| e.id == ep)
            .unwrap()
            .status
            .clone()
    };
    assert_eq!(status(running), Status::Downloading, "not stopped for it");
    assert_eq!(
        status(queued),
        Status::Queued,
        "overtaken, and the limit kept"
    );
}

fn put_pictures(cdn: &FakeCdn, n: usize) {
    for i in 1..=n {
        cdn.serve(
            &format!("/p/{i}.jpg"),
            b"\xff\xd8\xff\xe0picture".as_slice(),
        );
    }
}

/// A post of `n` pictures, as the extension sends one.
async fn add_post(h: &Harness, cdn: &FakeCdn, n: usize) -> Vec<EpisodeId> {
    use reelgene_core::resolver::post::{self, Picture};
    let pictures = (1..=n).map(|i| {
        let path = format!("/p/{i}.jpg");
        Picture {
            url: cdn.url(&format!("{path}?sig=a")),
            headers: vec![("Referer".into(), "https://site.example/".into())],
        }
    });
    let found = post::discovery("Spring", pictures.collect());
    let job = found.into_job(cdn.url("/post/1"), h.out());
    let id = h.engine.add(job).await.unwrap();
    let jobs = h.engine.snapshot().await.unwrap();
    let job = jobs.iter().find(|j| j.id == id).unwrap();
    job.episodes.iter().map(|e| e.id).collect()
}

#[tokio::test]
async fn a_posts_pictures_come_one_at_a_time_with_a_pause_unasked() {
    let cdn = FakeCdn::start().await;
    let mut h = harness("post").await;
    put_pictures(&cdn, 2);
    let ids = add_post(&h, &cdn, 2).await;
    let began = std::time::Instant::now();
    for (id, name) in ids
        .into_iter()
        .zip(["01 Spring #1.jpg", "02 Spring #2.jpg"])
    {
        assert_eq!(h.done(id).await, h.out().join("Spring").join(name));
    }
    let took = began.elapsed();
    assert!(took >= Duration::from_millis(900), "paused {took:?}");
    let hits = cdn.hits("/p/2.jpg");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].headers["referer"], "https://site.example/");
}

#[tokio::test]
async fn a_refused_picture_ends_its_post_and_nothing_more_is_asked_for() {
    for status in [403, 429] {
        let cdn = FakeCdn::start().await;
        let mut h = harness("post-refused").await;
        put_pictures(&cdn, 3);
        cdn.fail("/p/1.jpg", (0..9).map(|_| Fault::Status(status, None)));
        let ids = add_post(&h, &cdn, 3).await;
        for id in ids {
            let why = h.failed(id).await;
            assert!(why.contains(&status.to_string()), "{why}");
        }
        // 429 is asked again by the client itself, as often as it is set to.
        let tries = if status == 429 { 2 } else { 1 };
        assert_eq!(cdn.hits("/p/1.jpg").len(), tries);
        assert!(cdn.hits("/p/2.jpg").is_empty() && cdn.hits("/p/3.jpg").is_empty());
    }
}

#[tokio::test]
async fn a_finished_file_is_renamed_in_its_folder_never_over_another() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, 2, 0);
    let mut h = harness("rename").await;
    let url = cdn.url("/index.m3u8");
    // One episode titled as its series: a single video.
    let job = NewJob {
        note: Default::default(),
        title: "abc".into(),
        source: url.clone(),
        resolver: "direct".into(),
        spec: json!({ "url": url.as_str(), "kind": "hls" }),
        episodes: vec![EpisodeRef {
            index: 1,
            title: "abc".into(),
            hint: json!({}),
            kind: ItemKind::Video,
        }],
        episode_count: 1,
        out_dir: h.out(),
        template: "{title}".into(),
        quality: Quality::Best,
        replace_existing: false,
    };
    let id = h.engine.add(job).await.unwrap();
    let ep = h.engine.snapshot().await.unwrap()[0].episodes[0].id;
    let output = h.done(ep).await;
    assert_eq!(output, h.out().join("abc.ts"));

    // Not over another file; the extension stays; nothing typed is a path.
    std::fs::write(h.out().join("Taken.ts"), "mine").unwrap();
    let e = h.engine.rename(ep, "Taken").await.unwrap_err();
    assert!(e.to_string().contains("Taken.ts already exists"), "{e}");
    assert_eq!(std::fs::read(h.out().join("Taken.ts")).unwrap(), b"mine");
    assert!(h.engine.rename(ep, "  ").await.is_err());
    let name = reelgene_core::paths::sanitize_component("../My Show-03");
    let renamed = h.engine.rename(ep, "../My Show-03").await.unwrap();
    assert_eq!(
        renamed,
        h.out().join(format!("{name}.ts")),
        "in its own folder"
    );
    assert!(!output.exists());
    assert_eq!(std::fs::read(&renamed).unwrap(), expected(2, 0));
    let event = h
        .until("the rename", |e| matches!(e, Event::Renamed { .. }))
        .await;
    assert_eq!(
        event,
        Event::Renamed {
            job: id,
            episode: ep,
            title: name.clone(),
            job_title: Some(name.clone()),
            output: renamed.clone(),
        }
    );
    // Case alone is a rename of its own, not a clash with itself.
    let upper = name.to_uppercase();
    let cased = h.engine.rename(ep, &upper).await.unwrap();
    assert_eq!(std::fs::read(&cased).unwrap(), expected(2, 0));

    // Kept across a restart: the queue has the new path and title.
    h.engine.shutdown().await;
    let engine = Engine::start(config(&h.dir)).await.unwrap();
    let jobs = engine.snapshot().await.unwrap();
    assert_eq!(jobs[0].title, upper);
    assert_eq!(jobs[0].episodes[0].title, upper);
    assert_eq!(
        jobs[0].episodes[0].status,
        Status::Done {
            output: cased.clone()
        }
    );
}

/// A file under the name a job gets is kept, the new one beside it, unless
/// the user chose to replace it.
#[tokio::test]
async fn a_taken_name_keeps_both_unless_replacing_was_chosen() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, 2, 0);
    let mut h = harness("replace").await;
    let url = cdn.url("/index.m3u8");
    let out = h.out();
    let single = |replace_existing| NewJob {
        note: Default::default(),
        title: "abc".into(),
        source: url.clone(),
        resolver: "direct".into(),
        spec: json!({ "url": url.as_str(), "kind": "hls" }),
        episodes: vec![EpisodeRef {
            index: 1,
            title: "abc".into(),
            hint: json!({}),
            kind: ItemKind::Video,
        }],
        episode_count: 1,
        out_dir: out.clone(),
        template: "{title}".into(),
        quality: Quality::Best,
        replace_existing,
    };
    std::fs::create_dir_all(h.out()).unwrap();
    std::fs::write(h.out().join("abc.ts"), "old").unwrap();

    h.engine.add(single(false)).await.unwrap();
    let ep = h.engine.snapshot().await.unwrap()[0].episodes[0].id;
    let beside = h.done(ep).await;
    assert_eq!(beside, h.out().join("abc (2).ts"));
    assert_eq!(std::fs::read(h.out().join("abc.ts")).unwrap(), b"old");

    h.engine.add(single(true)).await.unwrap();
    let ep = h.engine.snapshot().await.unwrap()[1].episodes[0].id;
    let replaced = h.done(ep).await;
    assert_eq!(replaced, h.out().join("abc.ts"));
    assert_eq!(std::fs::read(&replaced).unwrap(), expected(2, 0));
    assert!(!h.out().join("abc (3).ts").exists());
}

/// A drive pulled out halfway: every part after it can only be thrown away.
#[tokio::test]
async fn a_folder_that_goes_midway_ends_the_download_at_once() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, 60, 0);
    // Long enough to take the folder away with nothing being written to it.
    cdn.fail("/seg001.ts", [Fault::Stall(Duration::from_millis(500))]);
    let mut h = harness("folder-gone").await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;
    h.segments_done(ep, 1).await;
    reached(&cdn, "/seg001.ts").await;
    // A file in its place, or the folder would only be made again.
    let parts = h.out().join(".reelgene");
    std::fs::remove_dir_all(&parts).unwrap();
    std::fs::write(&parts, b"in the way").unwrap();
    let asked = || (0..60).map(|i| seg_hits(&cdn, i)).sum::<usize>();
    let before = asked();
    h.failed(ep).await;
    assert!(
        asked() <= before + 3,
        "{} parts fetched after the folder went",
        asked() - before
    );
}

/// Four outages, each of them passed: the three retries are for one of them,
/// not for the whole night.
#[tokio::test]
async fn an_episode_that_gets_further_has_its_retries_back() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, 8, 0);
    let busy = |tries| vec![Fault::Status(503, Some(0)); 2 * tries];
    // Every round goes one part further, then finds the next one out of reach.
    for (round, i) in [1, 3, 5, 7].into_iter().enumerate() {
        cdn.fail(&format!("/seg{i:03}.ts"), busy(round + 1));
    }
    let mut h = harness_with("retries-back", |c| {
        c.retry_delays = vec![Duration::from_millis(10); 3];
    })
    .await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;
    let output = h.done(ep).await;
    assert_eq!(std::fs::read(output).unwrap(), expected(8, 0));
}

/// The other side of it: no further, no more tries.
#[tokio::test]
async fn an_episode_that_gets_no_further_fails_after_its_retries() {
    let cdn = FakeCdn::start().await;
    put_episode(&cdn, 4, 0);
    cdn.fail("/seg002.ts", vec![Fault::Status(503, Some(0)); 100]);
    let mut h = harness_with("retries-end", |c| {
        c.retry_delays = vec![Duration::from_millis(10); 3];
    })
    .await;
    let url = cdn.url("/index.m3u8");
    let ep = h.add(&url, &url).await;
    h.failed(ep).await;
    assert_eq!(
        seg_hits(&cdn, 2),
        // The first round gets the parts around it, which gives nothing
        // back: none had been used. Then three more, two tries in each.
        2 * 4,
        "the first round and three retries"
    );
}
