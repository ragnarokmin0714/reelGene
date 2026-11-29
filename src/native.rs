//! reelgene started by a browser, for the extension: a native messaging host.
//!
//! The browser runs the program a host manifest names (`browser::install`)
//! with the extension's origin (Chromium) or its manifest's path and the
//! extension's ID (Firefox) as arguments, writes messages to
//! stdin and reads the answers from stdout; nothing else may be written
//! there. Links go to the reelgene that is running, as `reelgene add` would
//! hand them over, or into the queue for the next time it opens.

use crate::cli::{self, AddArgs};
use reelgene_app::app::{App, OpenError};
use reelgene_app::browser::{self, Answer, Asked};
use reelgene_app::handoff::{self, Given, Reply};
use reelgene_app::instance::{Instance, LockError};
use reelgene_app::places::Places;
use std::process::ExitCode;

/// The extension, when a browser started this program for one: its origin
/// (Chromium) or its ID (Firefox).
pub fn caller() -> Option<String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    browser::called_by_extension(&args).map(str::to_owned)
}

pub fn run(rt: &tokio::runtime::Runtime, caller: &str) -> ExitCode {
    // The browser only starts us for the extension the manifest allows; one
    // that is not ours means something else started the program.
    if !browser::is_ours(caller) {
        eprintln!("reelgene: not our extension: {caller}");
        return ExitCode::FAILURE;
    }
    let (mut input, mut output) = (std::io::stdin().lock(), std::io::stdout().lock());
    loop {
        let answer = match browser::read_message(&mut input) {
            Ok(Some(message)) => rt.block_on(answer(&message)),
            Ok(None) => return ExitCode::SUCCESS,
            Err(e) => {
                let _ = browser::write_message(&mut output, &Answer::refused(e.to_string()));
                return ExitCode::FAILURE;
            }
        };
        if browser::write_message(&mut output, &answer).is_err() {
            return ExitCode::FAILURE;
        }
    }
}

async fn answer(message: &[u8]) -> Answer {
    match browser::parse(message) {
        Err(why) => Answer::refused(why),
        Ok(Asked::Hello) => match running() {
            Ok(running) => Answer {
                ok: true,
                version: Some(reelgene_app::VERSION),
                running: Some(running),
                ..Answer::default()
            },
            Err(e) => Answer::refused(e),
        },
        Ok(Asked::Add(links)) => add(links).await.unwrap_or_else(Answer::refused),
        Ok(Asked::Measure(links)) => measure(&links).await.unwrap_or_else(Answer::refused),
        Ok(Asked::Offer(offer)) => offer_to_window(offer).await.unwrap_or_else(Answer::refused),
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
    let (settings, _) = reelgene_app::settings::Settings::load(&places.settings_file());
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
        Err(LockError::Other(e)) => Err(e),
    }
}

async fn add(links: Vec<Given>) -> Result<Answer, String> {
    let count = links.len();
    let app = match App::open().await {
        Ok(app) => app,
        Err(OpenError::Running(data_dir)) => {
            let endpoint = handoff::endpoint(&data_dir)
                .ok_or("reelgene is running but cannot be reached from here")?;
            return match handoff::send(&endpoint, &handoff::request(links)).await? {
                Reply { ok: true, .. } => Ok(Answer {
                    ok: true,
                    running: Some(true),
                    queued: Some(count),
                    ..Answer::default()
                }),
                Reply { error, .. } => Err(error.unwrap_or_else(|| "refused".into())),
            };
        }
        Err(e) => return Err(e.into()),
    };
    // Nobody running: queued as `reelgene add` would, for the next start.
    let engine = app.engine(false).await?;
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
        result = cli::add(&app, &engine, &args, &mut |line| log::info!("{line}")).await;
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
