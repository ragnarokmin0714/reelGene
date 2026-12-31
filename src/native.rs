//! reelgene started by a browser, for the extension: a native messaging host.
//!
//! The browser runs the program a host manifest names (`browser::install`)
//! with the extension's origin (Chromium) or its manifest's path and the
//! extension's ID (Firefox) as arguments, writes messages to
//! stdin and reads the answers from stdout; nothing else may be written
//! there. Links go to the reelgene that is running, which opens its window
//! to name them; with none running they are kept for that window
//! (`to_name`) and reelgene is started. A program built without the window
//! queues them for its next start instead, as `reelgene add` would.
//!
//! The browser shows only "Error when communicating with the native
//! messaging host" when something goes wrong here, so every start, message,
//! answer and failure goes to the log file (links redacted), where a problem
//! report picks it up.

use crate::cli::{self, AddArgs};
use reelgene_app::app::{App, OpenError};
use reelgene_app::browser::{self, Answer, Asked};
use reelgene_app::handoff::{self, Given, GivenPost, Reply};
use reelgene_app::instance::{Instance, LockError};
use reelgene_app::places::Places;
use reelgene_app::to_name::Keep;
use reelgene_core::net::redact;
use std::process::ExitCode;

/// The extension, when a browser started this program for one: its origin
/// (Chromium) or its ID (Firefox).
pub fn caller() -> Option<String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    browser::called_by_extension(&args).map(str::to_owned)
}

pub fn run(rt: &tokio::runtime::Runtime, caller: &str) -> ExitCode {
    if let Ok(places) = Places::detect() {
        reelgene_app::logging::init(&places.data_dir);
    }
    // The browser only starts us for the extension the manifest allows; one
    // that is not ours means something else started the program.
    if !browser::is_ours(caller) {
        log::warn!("started for an extension that is not ours: {caller}");
        eprintln!("reelgene: not our extension: {caller}");
        return ExitCode::FAILURE;
    }
    // Which program the browser starts: a host manifest left pointing at an
    // older copy is one way to get a browser's error and no answer.
    let program = std::env::current_exe()
        .map_or_else(|e| format!("(unknown: {e})"), |p| p.display().to_string());
    let args: Vec<String> = std::env::args().skip(1).collect();
    log::info!(
        "{} started by the browser as {program} {}, process {}",
        reelgene_app::VERSION,
        args.join(" "),
        std::process::id()
    );
    let (mut input, mut output) = (std::io::stdin().lock(), std::io::stdout().lock());
    let mut answered = 0;
    loop {
        let answer = match browser::read_message(&mut input) {
            Ok(Some(message)) => rt.block_on(answer(&message)),
            Ok(None) => {
                if answered == 0 {
                    log::warn!("the browser closed the connection without asking anything");
                }
                return ExitCode::SUCCESS;
            }
            Err(e) => {
                log::warn!("cannot read the browser's message: {e}");
                let _ = browser::write_message(&mut output, &Answer::refused(e.to_string()));
                return ExitCode::FAILURE;
            }
        };
        if let Err(e) = browser::write_message(&mut output, &answer) {
            log::warn!("cannot answer the browser: {e}");
            return ExitCode::FAILURE;
        }
        answered += 1;
    }
}

async fn answer(message: &[u8]) -> Answer {
    let asked = match browser::parse(message) {
        Ok(asked) => asked,
        Err(why) => {
            log::warn!("refused a message: {why}");
            return Answer::refused(why);
        }
    };
    let what = describe(&asked);
    let answer = reply(asked).await;
    match (&answer.error, answer.ok) {
        (Some(why), _) => log::warn!("{what}: refused: {why}"),
        (None, ok) => log::info!("{what}: {}", outcome(&answer, ok)),
    }
    answer
}

/// What was asked, fit for the log: links redacted, no titles.
fn describe(asked: &Asked) -> String {
    let links = |urls: Vec<String>| {
        let n = urls.len();
        let s = if n == 1 { "" } else { "s" };
        format!("{n} link{s} ({})", urls.join(", "))
    };
    match asked {
        Asked::Hello => "hello".into(),
        Asked::Add(given) => format!(
            "add {}",
            links(
                given
                    .iter()
                    .map(|g| url::Url::parse(&g.url)
                        .map_or_else(|_| "not a link".into(), |u| redact(&u)))
                    .collect()
            )
        ),
        Asked::Measure(asked) => format!(
            "measure {}",
            links(asked.iter().map(|l| redact(&l.url)).collect())
        ),
        // One address says where they are; a hundred would drown the log.
        Asked::Post(post) => format!(
            "post of {} picture(s), the first {}",
            post.pictures.len(),
            post.pictures
                .first()
                .and_then(|p| url::Url::parse(&p.url).ok())
                .map_or_else(|| "not a link".into(), |u| redact(&u))
        ),
        Asked::Offer(offer) => format!(
            "offer {}",
            links(offer.links.iter().map(|l| redact(&l.url)).collect())
        ),
    }
}

fn outcome(answer: &Answer, ok: bool) -> String {
    if !ok {
        return "not done".into();
    }
    if let Some(n) = answer.waiting {
        return match answer.starting {
            Some(true) => format!("{n} kept to be named; starting reelgene"),
            _ => format!("{n} kept to be named when reelgene opens"),
        };
    }
    match (answer.running, answer.queued, &answer.measured) {
        (_, _, Some(judged)) => format!("measured {}", judged.len()),
        (Some(true), Some(n), _) => format!("{n} handed to the reelgene open"),
        (Some(false), Some(n), _) => format!("{n} queued for the next start"),
        (Some(true), None, _) => "reelgene is open".into(),
        (Some(false), None, _) => "reelgene is not open".into(),
        (None, ..) => "done".into(),
    }
}

async fn reply(asked: Asked) -> Answer {
    match asked {
        Asked::Hello => match running() {
            Ok(running) => Answer {
                ok: true,
                version: Some(reelgene_app::VERSION),
                program: browser::this_program()
                    .ok()
                    .map(|p| p.display().to_string()),
                running: Some(running),
                ..Answer::default()
            },
            Err(e) => Answer::refused(e),
        },
        Asked::Add(links) => add(links).await.unwrap_or_else(Answer::refused),
        Asked::Measure(links) => measure(&links).await.unwrap_or_else(Answer::refused),
        Asked::Post(post) => add_post(post).await.unwrap_or_else(Answer::refused),
        Asked::Offer(offer) => offer_to_window(offer).await.unwrap_or_else(Answer::refused),
    }
}

/// Only the reelgene that opened the page holds its token: with none
/// running, there is nobody to offer the links to, and nothing is queued.
async fn offer_to_window(offer: reelgene_app::handoff::Offer) -> Result<Answer, String> {
    let places = Places::detect()?;
    if !running()? {
        return Err("reelgene is not open: it waits for a page only while it runs".into());
    }
    let endpoint = handoff::endpoint(&places.data_dir)
        .ok_or("reelgene is running but cannot be reached from here")?;
    let request = handoff::Request::Offer {
        token: offer.token,
        title: offer.title,
        links: offer
            .links
            .into_iter()
            .map(|l| Given {
                url: l.url.into(),
                title: l.title,
                headers: l.headers,
            })
            .collect(),
    };
    match handoff::send(&endpoint, &request).await? {
        Reply { ok: true, .. } => Ok(Answer {
            ok: true,
            running: Some(true),
            ..Answer::default()
        }),
        Reply { error, .. } => Err(error.unwrap_or_else(|| "refused".into())),
    }
}

/// Read the playlists through the proxy the settings name, as downloads do.
async fn measure(links: &[reelgene_app::handoff::Link]) -> Result<Answer, String> {
    let places = Places::detect()?;
    let (settings, warning) = reelgene_app::settings::Settings::load(&places.settings_file());
    if let Some(warning) = warning {
        log::warn!("{}", warning.detail);
    }
    let config = reelgene_app::app::http_config(&settings)?;
    let http = reelgene_core::http::Http::new(config).map_err(|e| e.to_string())?;
    Ok(Answer {
        ok: true,
        measured: Some(browser::measure(&http, links).await),
        ..Answer::default()
    })
}

/// Whether a reelgene holds the queue now. The lock is let go at once.
fn running() -> Result<bool, String> {
    let places = Places::detect()?;
    match Instance::acquire(&places.data_dir) {
        Ok(_) => Ok(false),
        Err(LockError::Running) => Ok(true),
        Err(LockError::Other(e)) => Err(e.into()),
    }
}

async fn add(links: Vec<Given>) -> Result<Answer, String> {
    let places = Places::detect()?;
    if running()? {
        return hand_over(&places, links).await;
    }
    if cfg!(feature = "gui") {
        later(&places, links.into_iter().map(Keep::Link).collect(), true)
    } else {
        queue(links).await
    }
}

/// A post's pictures, as one job: to the reelgene running, whose window
/// shows them first; else kept for the window as links are.
async fn add_post(post: GivenPost) -> Result<Answer, String> {
    let places = Places::detect()?;
    if !running()? {
        return if cfg!(feature = "gui") {
            later(&places, vec![Keep::Post(post)], true)
        } else {
            queue_post(post).await
        };
    }
    let count = post.pictures.len();
    let endpoint = handoff::endpoint(&places.data_dir)
        .ok_or("reelgene is running but cannot be reached from here")?;
    match handoff::send(&endpoint, &handoff::Request::Post(post.clone())).await {
        Ok(Reply { ok: true, .. }) => Ok(Answer {
            ok: true,
            running: Some(true),
            queued: Some(count),
            ..Answer::default()
        }),
        // One by one they would be so many downloads, not a post.
        Ok(Reply { error: Some(e), .. }) if e == handoff::NOT_A_REQUEST => Err(
            "the reelgene that is open is an older version, which takes no pictures from here: \
             close it, then try again"
                .into(),
        ),
        Ok(Reply { error, .. }) => Err(error.unwrap_or_else(|| "refused".into())),
        Err(e) if cfg!(feature = "gui") => {
            log::warn!("cannot reach the reelgene running ({e}): kept for its window");
            later(&places, vec![Keep::Post(post)], false)
        }
        Err(e) => Err(e),
    }
}

/// As `queue`, for a post.
async fn queue_post(post: GivenPost) -> Result<Answer, String> {
    let post = handoff::check_post(post)?;
    let count = post.pictures.len();
    let app = App::open().await.map_err(String::from)?;
    let (engine, _) = app.engine(false).await?;
    let added = engine.add(cli::post_job(&app, post)).await;
    engine.shutdown().await;
    added.map_err(|e| e.to_string())?;
    Ok(Answer {
        ok: true,
        running: Some(false),
        queued: Some(count),
        ..Answer::default()
    })
}

/// To the reelgene running: its window opens to name them. A window older
/// than that does not know the request, and reads them as it always did.
/// One still starting, not listening yet, finds them kept when it is.
async fn hand_over(places: &Places, links: Vec<Given>) -> Result<Answer, String> {
    let count = links.len();
    let endpoint = handoff::endpoint(&places.data_dir)
        .ok_or("reelgene is running but cannot be reached from here")?;
    let download = handoff::Request::Download {
        links: links.clone(),
    };
    let mut reply = match handoff::send(&endpoint, &download).await {
        Ok(reply) => reply,
        Err(e) if cfg!(feature = "gui") => {
            log::warn!("cannot reach the reelgene running ({e}): kept for its window");
            let links = links.into_iter().map(Keep::Link).collect();
            return later(places, links, false);
        }
        Err(e) => return Err(e),
    };
    if !reply.ok && reply.error.as_deref() == Some(handoff::NOT_A_REQUEST) {
        reply = handoff::send(&endpoint, &handoff::request(links)).await?;
    }
    match reply {
        Reply { ok: true, .. } => Ok(Answer {
            ok: true,
            running: Some(true),
            queued: Some(count),
            ..Answer::default()
        }),
        Reply { error, .. } => Err(error.unwrap_or_else(|| "refused".into())),
    }
}

/// Kept for the window (`to_name`), which is started when `start` and none
/// runs. `REELGENE_NO_START` keeps them and starts nothing: the tests, which
/// must not leave windows open.
fn later(places: &Places, sent: Vec<Keep>, start: bool) -> Result<Answer, String> {
    reelgene_app::to_name::keep(&places.data_dir, &sent)
        .map_err(|e| format!("cannot keep the links for reelgene: {e}"))?;
    let starting = start
        && std::env::var_os("REELGENE_NO_START").is_none()
        && std::env::current_exe()
            .and_then(|exe| reelgene_app::platform::start_apart(&exe))
            .inspect_err(|e| log::warn!("cannot start reelgene: {e}"))
            .is_ok();
    Ok(Answer {
        ok: true,
        running: Some(!start),
        waiting: Some(sent.len()),
        starting: Some(starting),
        ..Answer::default()
    })
}

/// Queued as `reelgene add` would, for the next start: a program built
/// without the window has nowhere to name them.
async fn queue(links: Vec<Given>) -> Result<Answer, String> {
    let count = links.len();
    let app = match App::open().await {
        Ok(app) => app,
        // Started meanwhile.
        Err(OpenError::Running(_)) => return hand_over(&Places::detect()?, links).await,
        Err(e) => return Err(e.into()),
    };
    // A damaged queue set aside is told in the log: stdout is the browser's.
    let (engine, _) = app.engine(false).await?;
    let mut result = Ok(());
    for link in links {
        let args = AddArgs {
            urls: vec![link.url],
            out: None,
            title: link.title,
            episodes: None,
            quality: None,
            template: None,
            resolver: None,
            headers: link
                .headers
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect(),
        };
        result = cli::add(&app, &engine, &args, None, &mut |line| log::info!("{line}"))
            .await
            .map(drop);
        if result.is_err() {
            break;
        }
    }
    engine.shutdown().await;
    result.map(|()| Answer {
        ok: true,
        running: Some(false),
        queued: Some(count),
        ..Answer::default()
    })
}
