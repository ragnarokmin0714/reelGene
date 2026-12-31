//! The window, driven headless through its accessibility tree: what a user
//! sees and clicks, against a real engine and a local server.

use super::desktop::Desktop;
use super::dialogs::Field;
use super::text::EN;
use super::{Gui, Msg};
use crate::tray::TrayCmd;
use async_trait::async_trait;
use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use reelgene_app::settings::Settings;
use reelgene_core::detect;
use reelgene_core::engine::{Command, Engine, EngineConfig, Status};
use reelgene_core::resolver::{
    Ctx, Discovered, EpisodeRef, ItemKind, MediaKind, Registry, Resolved, Resolver,
};
use reelgene_core::store::NewJob;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use url::Url;

/// A site with a five-episode series, so the episode picker shows up.
struct Series {
    playlist: Url,
}

#[async_trait]
impl Resolver for Series {
    fn id(&self) -> &'static str {
        "series-test"
    }

    fn matches(&self, url: &Url) -> bool {
        // On this machine too: a public page may not lead to a local video.
        url.host_str() == Some("series.test") || url.path() == "/series"
    }

    async fn discover(&self, _url: &Url, _cx: Ctx<'_>) -> reelgene_core::Result<Discovered> {
        Ok(Discovered {
            title: "Series".into(),
            spec: json!({ "url": self.playlist.as_str() }),
            episodes: (1..=5)
                .map(|i| EpisodeRef {
                    index: i,
                    title: format!("Episode {i}"),
                    hint: json!({}),
                    kind: ItemKind::Video,
                })
                .collect(),
        })
    }

    async fn resolve(
        &self,
        spec: &Value,
        _hint: &Value,
        _cx: Ctx<'_>,
    ) -> reelgene_core::Result<Resolved> {
        Ok(Resolved {
            url: Url::parse(spec["url"].as_str().unwrap_or_default()).expect("test spec"),
            kind: MediaKind::Hls,
            headers: Vec::new(),
        })
    }
}

fn serve(routes: HashMap<&'static str, Vec<u8>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            let _ = reader.read_line(&mut first);
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                line.clear();
            }
            // Signed links carry a query; the files are found by path.
            let target = first.split_whitespace().nth(1).unwrap_or("/");
            let path = target.split('?').next().unwrap_or(target);
            let mut stream = stream;
            let body = routes.get(path);
            let head = match body {
                Some(b) => format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    b.len()
                ),
                None => "HTTP/1.1 404 X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
            };
            let _ = stream.write_all(head.as_bytes());
            if let Some(b) = body {
                let _ = stream.write_all(b);
            }
        }
    });
    base
}

fn playlist_routes() -> HashMap<&'static str, Vec<u8>> {
    HashMap::from([
        (
            "/show/ep01/index.m3u8",
            b"#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\na.ts\n#EXT-X-ENDLIST\n".to_vec(),
        ),
        ("/show/ep01/a.ts", b"video".to_vec()),
        (
            "/show/ep02/index.m3u8",
            b"#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\na.ts\n#EXT-X-ENDLIST\n".to_vec(),
        ),
        ("/show/ep02/a.ts", b"more video".to_vec()),
        (
            "/multi/master.m3u8",
            b"#EXTM3U\n\
              #EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080\nv1080.m3u8\n\
              #EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360\nv360.m3u8\n"
                .to_vec(),
        ),
        (
            "/multi/v1080.m3u8",
            b"#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nhi.ts\n#EXT-X-ENDLIST\n".to_vec(),
        ),
        (
            "/multi/v360.m3u8",
            b"#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nlo.ts\n#EXT-X-ENDLIST\n".to_vec(),
        ),
        ("/multi/hi.ts", b"sharp".to_vec()),
        ("/multi/lo.ts", b"soft".to_vec()),
    ])
}

struct Env {
    rt: tokio::runtime::Runtime,
    dir: PathBuf,
    engine: Engine,
    base: String,
}

impl Drop for Env {
    fn drop(&mut self) {
        self.rt.block_on(self.engine.shutdown());
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn env(tag: &str) -> Env {
    env_of(tag, "/show/ep01/index.m3u8")
}

/// The series' episodes all play the playlist at `path`.
fn env_of(tag: &str, path: &str) -> Env {
    let base = serve(playlist_routes());
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let dir = std::env::temp_dir().join(format!("reelgene-gui-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut registry = Registry::new();
    registry.add(Box::new(Series {
        playlist: Url::parse(&format!("{base}{path}")).unwrap(),
    }));
    let engine = rt
        .block_on(Engine::start(EngineConfig {
            registry,
            autostart: false,
            retry_delays: Vec::new(),
            ..EngineConfig::default()
        }))
        .unwrap();
    Env {
        rt,
        dir,
        engine,
        base,
    }
}

/// Everything inside the test's folder, as `REELGENE_HOME` would lay it out.
fn places(env: &Env) -> reelgene_app::places::Places {
    reelgene_app::places::Places {
        portable: false,
        config_dir: env.dir.clone(),
        data_dir: env.dir.clone(),
        downloads: env.dir.join("downloads"),
        exe_dir: None,
        user_downloads: None,
    }
}

struct State {
    desktop: Arc<Desktop>,
    gui: Option<Gui>,
}

impl State {
    fn gui(&mut self) -> &mut Gui {
        self.gui
            .as_mut()
            .expect("the first frame builds the window")
    }
}

/// What `run` sets up once: the part that outlives windows.
fn desktop(env: &Env, settings: Settings, save: bool) -> Arc<Desktop> {
    desktop_on(&env.rt, env, settings, save)
}

/// Its work apart from the engine's, which runs on `env.rt`.
fn desktop_on(
    rt: &tokio::runtime::Runtime,
    env: &Env,
    settings: Settings,
    save: bool,
) -> Arc<Desktop> {
    let (yt_dlp, _) = reelgene_app::app::yt_dlp_config(&settings, &places(env));
    Desktop::start(
        rt.handle().clone(),
        env.engine.clone(),
        settings,
        places(env),
        save,
        None,
        None,
        reelgene_core::tools::YtDlpTool::new(yt_dlp),
        Vec::new(),
        false,
        false,
    )
}

/// A window onto `desktop`, as each `run_native` opens one.
fn open_with(
    builder: egui_kittest::HarnessBuilder<State>,
    desktop: Arc<Desktop>,
) -> Harness<'static, State> {
    let mut h = builder.build_ui_state(
        |ui: &mut egui::Ui, s: &mut State| {
            if s.gui.is_none() {
                s.gui = Some(Gui::new(ui.ctx(), Arc::clone(&s.desktop), None));
            }
            s.gui().frame(ui);
        },
        State { desktop, gui: None },
    );
    settle(&mut h);
    h
}

fn open(desktop: Arc<Desktop>) -> Harness<'static, State> {
    open_with(Harness::builder().with_size([900.0, 640.0]), desktop)
}

fn window(env: &Env, settings: Settings) -> Harness<'static, State> {
    open(desktop(env, settings, true))
}

fn english() -> Settings {
    Settings {
        language: Some("en".into()),
        ..Settings::default()
    }
}

/// Step the window until `done` holds; background work lands in between.
/// Then two frames more: a window seen on its first frame is egui's
/// invisible sizing pass, where a click lands nowhere. Clicking it at once
/// failed only when its link was read late (a busy machine: Windows CI).
fn until(
    h: &mut Harness<'static, State>,
    what: &str,
    done: impl Fn(&Harness<'static, State>) -> bool,
) {
    for _ in 0..300 {
        h.step();
        if done(h) {
            h.run_steps(2);
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

/// A few frames: enough for a modal to open or close.
fn settle(h: &mut Harness<'static, State>) {
    h.run_steps(5);
}

/// The queue once it holds `n` jobs: Add closes its window at once, and
/// the job reaches the engine from a background task after.
fn queued(env: &Env, n: usize) -> Vec<reelgene_core::engine::JobView> {
    for _ in 0..300 {
        let jobs = env.rt.block_on(env.engine.snapshot()).unwrap();
        if jobs.len() >= n {
            return jobs;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {n} job(s) queued");
}

fn type_link(h: &mut Harness<'static, State>, link: &str) {
    let input = h.get_by_role(egui::accesskit::Role::TextInput);
    input.focus();
    input.type_text(link);
    settle(h);
    h.get_by_label(EN.add).click();
    settle(h);
}

#[test]
fn an_empty_queue_says_how_to_start() {
    let env = env("empty");
    let mut h = window(&env, english());
    settle(&mut h);
    let _ = h.get_by_label(EN.empty_title);
    let _ = h.get_by_label(EN.start);
    let _ = h.get_by_label(EN.no_ffmpeg);
}

thread_local! {
    /// What the test's clipboard holds; the window reads it on its thread.
    static CLIPBOARD: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

fn test_clipboard() -> Result<String, String> {
    Ok(CLIPBOARD.with(|c| c.borrow().clone()))
}

fn copy(text: &str) {
    CLIPBOARD.with(|c| *c.borrow_mut() = text.to_owned());
}

#[test]
fn the_paste_button_reads_the_copied_link_at_once() {
    let env = env("paste-button");
    let mut h = window(&env, english());
    h.state_mut().gui().read_clipboard = test_clipboard;
    copy(&format!("look: {}/show/ep01/index.m3u8 !", env.base));
    h.get_by_label(EN.paste_button).click();
    until(&mut h, "the job row", |h| {
        h.query_all_by_label("ep01").next().is_some()
    });
    assert!(
        h.state_mut().gui().input.is_empty(),
        "nothing left to clear"
    );

    copy("not a link at all");
    h.get_by_label(EN.paste_button).click();
    settle(&mut h);
    assert_eq!(
        h.state_mut().gui().input,
        "not a link at all",
        "left to look at"
    );
    let _ = h.get_by_label(&EN.no_link("not a link at all"));

    copy("   ");
    h.get_by_label(EN.paste_button).click();
    settle(&mut h);
    let _ = h.get_by_label(EN.clipboard_empty);
}

#[test]
fn the_link_field_has_a_menu_to_paste_and_clear() {
    let env = env("paste-menu");
    let mut h = window(&env, english());
    h.state_mut().gui().read_clipboard = test_clipboard;
    copy("https://example.com/a.m3u8");
    h.get_by_role(egui::accesskit::Role::TextInput)
        .click_secondary();
    settle(&mut h);
    h.get_by_label(EN.paste).click();
    settle(&mut h);
    assert_eq!(
        h.state_mut().gui().input,
        "https://example.com/a.m3u8",
        "pasted, not read yet"
    );
    h.get_by_role(egui::accesskit::Role::TextInput)
        .click_secondary();
    settle(&mut h);
    let _ = h.get_by_label(EN.select_all);
    h.get_by_label(EN.clear_input).click();
    settle(&mut h);
    assert!(h.state_mut().gui().input.is_empty());
}

#[test]
fn a_pasted_playlist_is_read_queued_and_downloaded() {
    let env = env("paste");
    let mut h = window(&env, english());
    type_link(&mut h, &format!("{}/show/ep01/index.m3u8", env.base));
    until(&mut h, "the job row", |h| {
        h.query_all_by_label("ep01").next().is_some()
    });
    // The row comes from the engine's event, the toast from `add` returning:
    // either may be first.
    until(&mut h, "the toast that confirms it", |h| {
        h.query_by_label_contains("Added: ep01").is_some()
    });

    h.get_by_label(EN.start).click();
    until(&mut h, "the download to finish", |h| {
        h.query_by_label_contains(EN.done).is_some()
    });
    // One video: straight in the download folder, no folder of its own.
    let file = env.dir.join("downloads").join("ep01.ts");
    assert_eq!(std::fs::read(file).unwrap(), b"video");
}

#[test]
fn several_links_pasted_at_once_are_all_queued() {
    let env = env("paste-many");
    let mut h = window(&env, english());
    let input = h.get_by_role(egui::accesskit::Role::TextInput);
    input.focus();
    settle(&mut h);
    // As copied from a list: one link a line. The one-line box turns the
    // line breaks into spaces, and every link is read.
    h.event(egui::Event::Paste(format!(
        "{0}/show/ep01/index.m3u8\n{0}/show/ep02/index.m3u8\n",
        env.base
    )));
    settle(&mut h);
    h.get_by_label(EN.add).click();
    until(&mut h, "both in the queue", |h| {
        h.query_all_by_label("ep01").next().is_some()
            && h.query_all_by_label("ep02").next().is_some()
    });
}

#[test]
fn a_series_opens_the_episode_picker_and_a_range_picks_episodes() {
    let env = env("pick");
    let mut h = window(&env, english());
    type_link(&mut h, "https://series.test/show/1");
    until(&mut h, "the picker", |h| {
        h.query_by_label((EN.pick_title)(reelgene_core::resolver::Items::Episodes))
            .is_some()
    });
    assert!(
        h.query_by_label("Add 5 episodes").is_some(),
        "all episodes start checked"
    );

    h.get_by_label(EN.none).click();
    settle(&mut h);
    let range = h.get_by_label(EN.range_hint);
    range.focus();
    range.type_text("2-3");
    settle(&mut h);
    h.get_by_label(EN.apply).click();
    settle(&mut h);
    h.get_by_label("Add 2 episodes").click();
    until(&mut h, "the series in the queue", |h| {
        h.query_by_label("Episode 3").is_some()
    });
    assert!(h.query_by_label("Episode 2").is_some());
    assert!(
        h.query_by_label("Episode 1").is_none(),
        "unchecked episodes stay out"
    );
}

/// Decrypted pieces of a video: MPEG-TS packets, a sync byte every 188.
fn ts_piece(seed: u8) -> Vec<u8> {
    (0..188 * 3)
        .map(|i| if i % 188 == 0 { 0x47 } else { seed })
        .collect()
}

/// A playlist as a browser's developer tools show it, every link absolute
/// and signed, its two pieces served beside it.
fn pasted_playlist() -> String {
    let base = serve(HashMap::from([
        ("/v/abc/abc0.ts", ts_piece(1)),
        ("/v/abc/abc1.ts", ts_piece(2)),
    ]));
    format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:6\n\
         #EXTINF:5.000,\n{base}/v/abc/abc0.ts?auth_key=1-r-0-aa\n\
         #EXTINF:5.000,\n{base}/v/abc/abc1.ts?auth_key=1-r-0-bb\n#EXT-X-ENDLIST\n"
    )
}

#[test]
fn a_playlist_pasted_into_the_link_field_is_checked_and_downloaded() {
    let env = env("pasted");
    let mut h = window(&env, english());
    let input = h.get_by_role(egui::accesskit::Role::TextInput);
    input.focus();
    settle(&mut h);
    h.event(egui::Event::Paste(pasted_playlist()));
    settle(&mut h);
    let _ = h.get_by_label(EN.paste_title);
    let _ = h.get_by_label_contains("2 pieces · 0:10");
    assert!(
        h.state_mut().gui().input.is_empty(),
        "not flattened into the link field"
    );
    // Untitled, it is named after its folder; with no episode of that
    // name anywhere, it is the first.
    assert_eq!(field_value(&h, EN.paste_name), "");
    assert_eq!(field_value(&h, EN.paste_episode_help), "1");
    assert_eq!(field_value(&h, EN.paste_file_help), "abc-1");

    // Checked unasked: its links expire.
    until(&mut h, "the check to pass", |h| {
        h.query_by_label_contains((EN.paste_passed)(false))
            .is_some()
    });
    retype(&mut h, EN.paste_name, "My Show");
    retype(&mut h, EN.paste_episode_help, "03");
    assert_eq!(
        field_value(&h, EN.paste_file_help),
        "My Show-3",
        "no leading zeros"
    );
    h.get_by_label(EN.paste_add).click();
    settle(&mut h);
    assert!(
        h.query_by_label(EN.paste_title).is_none(),
        "the window closed"
    );
    h.get_by_label(EN.start).click();
    until(&mut h, "the download to finish", |h| {
        h.query_by_label_contains(EN.done).is_some()
    });
    let file = env.dir.join("downloads").join("My Show-3.ts");
    assert_eq!(
        std::fs::read(file).unwrap(),
        [ts_piece(1), ts_piece(2)].concat()
    );

    // The next one is most often the next episode: after the newest of
    // this title in the download folder.
    let input = h.get_by_role(egui::accesskit::Role::TextInput);
    input.focus();
    settle(&mut h);
    h.event(egui::Event::Paste(pasted_playlist()));
    settle(&mut h);
    assert_eq!(field_value(&h, EN.paste_name), "My Show");
    assert_eq!(field_value(&h, EN.paste_episode_help), "4");
    assert_eq!(field_value(&h, EN.paste_file_help), "My Show-4");
    let _ = h.get_by_label(&(EN.paste_found)(1, "3"));
}

#[test]
fn the_file_name_is_shown_whole_and_can_be_typed_over() {
    let env = env("paste-names");
    let downloads = env.dir.join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    for name in [
        "My Show-01.mp4",
        "my show-2.ts",
        "My Show-05.mp4",
        "notes.txt",
    ] {
        std::fs::write(downloads.join(name), "x").unwrap();
    }
    let mut h = window(&env, english());
    h.state_mut().gui().last_paste = Some(super::paste::Last {
        title: "My Show".into(),
        episode: "8".into(),
    });
    h.state_mut()
        .gui()
        .act(super::Action::OpenPasted(Some(pasted_playlist())));
    settle(&mut h);
    // On from the folder's newest, a missing episode or not.
    assert_eq!(field_value(&h, EN.paste_episode_help), "6");
    assert_eq!(field_value(&h, EN.paste_file_help), "My Show-6");
    let _ = h.get_by_label(&(EN.paste_found)(3, "5"));
    let _ = h.get_by_label(EN.paste_missing);
    // A missing one is a click away.
    h.get_by_label("3").click();
    settle(&mut h);
    assert_eq!(field_value(&h, EN.paste_episode_help), "3");
    assert_eq!(field_value(&h, EN.paste_file_help), "My Show-3");
    // One that is there is said to be, with what to do about it: keep
    // both (unless changed), replace it, or take the next free number.
    retype(&mut h, EN.paste_episode_help, "2");
    let _ = h.get_by_label(&(EN.paste_episode_taken)("2"));
    let replacing = |h: &mut Harness<'static, State>| {
        let g = h.state_mut().gui();
        match &g.dialog {
            Some(super::Dialog::Paste(form)) => {
                form.job(&g.settings, &g.desktop.places)
                    .expect("ready to add")
                    .replace_existing
            }
            _ => panic!("the window is open"),
        }
    };
    let _ = h.get_by_label(&(EN.paste_taken_keep)("My Show-2 (2).ts"));
    assert!(!replacing(&mut h), "keeping both unless asked");
    h.get_by_label(&(EN.paste_taken_replace)("My Show-2.ts"))
        .click();
    settle(&mut h);
    assert!(replacing(&mut h));
    h.get_by_label(&(EN.paste_taken_next)("6")).click();
    settle(&mut h);
    assert_eq!(field_value(&h, EN.paste_episode_help), "6");
    assert!(h.query_by_label(EN.paste_name_taken).is_none());
    assert!(!replacing(&mut h), "a free name replaces nothing");
    retype(&mut h, EN.paste_episode_help, "2");

    // A name of one's own stays as typed until set back.
    retype(&mut h, EN.paste_file_help, "Director's cut");
    let _ = h.get_by_label(EN.paste_file_own);
    retype(&mut h, EN.paste_episode_help, "7");
    assert_eq!(field_value(&h, EN.paste_file_help), "Director's cut");
    let job = match &h.state_mut().gui().dialog {
        Some(super::Dialog::Paste(form)) => form.name(),
        _ => panic!("the window is open"),
    };
    assert_eq!(job, "Director's cut");
    h.get_by_label(EN.paste_file_default).click();
    settle(&mut h);
    assert_eq!(field_value(&h, EN.paste_file_help), "My Show-7");
    assert!(h.query_by_label(EN.paste_file_own).is_none());

    // On from the last one added instead, kept in the settings.
    h.get_by_label(EN.paste_count_help).click();
    settle(&mut h);
    h.get_by_label(EN.paste_count_previous).click();
    settle(&mut h);
    assert!(!h.state_mut().gui().settings.episodes_from_folder());
    h.get_by_label(EN.cancel).click();
    settle(&mut h);
    h.state_mut()
        .gui()
        .act(super::Action::OpenPasted(Some(pasted_playlist())));
    settle(&mut h);
    assert_eq!(field_value(&h, EN.paste_episode_help), "9");
    let saved = reelgene_app::settings::Settings::load(&places(&env).settings_file());
    assert!(!saved.0.episodes_from_folder(), "kept for next time");
}

#[test]
fn a_finished_file_is_renamed_from_its_row() {
    let env = env("rename");
    let mut h = window(&env, english());
    let input = h.get_by_role(egui::accesskit::Role::TextInput);
    input.focus();
    settle(&mut h);
    h.event(egui::Event::Paste(pasted_playlist()));
    settle(&mut h);
    until(&mut h, "the check to pass", |h| {
        h.query_by_label_contains((EN.paste_passed)(false))
            .is_some()
    });
    h.get_by_label(EN.paste_add).click();
    settle(&mut h);
    h.get_by_label(EN.start).click();
    until(&mut h, "the download to finish", |h| {
        h.query_by_label_contains(EN.done).is_some()
    });
    let downloads = env.dir.join("downloads");
    assert!(downloads.join("abc-1.ts").exists());

    let button = egui::accesskit::Role::Button;
    h.get_by_role_and_label(button, EN.rename_title).click();
    settle(&mut h);
    assert_eq!(
        field_value(&h, EN.rename_title),
        "abc-1",
        "without its extension"
    );
    // Another file's name is refused, and the window stays to try again.
    std::fs::write(downloads.join("Taken.ts"), "mine").unwrap();
    retype(&mut h, EN.rename_title, "Taken");
    h.get_by_role_and_label(button, EN.rename).click();
    until(&mut h, "the refusal", |h| {
        h.query_by_label_contains("Taken.ts already exists")
            .is_some()
    });
    assert_eq!(std::fs::read(downloads.join("Taken.ts")).unwrap(), b"mine");

    retype(&mut h, EN.rename_title, "My Show-03");
    h.key_press(egui::Key::Enter);
    until(&mut h, "the rename", |h| {
        h.query_by_label(&(EN.renamed)("My Show-03.ts")).is_some()
    });
    assert!(
        h.query_by_label(EN.rename_help).is_none(),
        "the window closed"
    );
    assert!(!downloads.join("abc-1.ts").exists());
    assert_eq!(
        std::fs::read(downloads.join("My Show-03.ts")).unwrap(),
        [ts_piece(1), ts_piece(2)].concat()
    );
    // The row and its card say the new name.
    assert!(h.query_all_by_label("My Show-03").count() >= 2);
}

static OPENED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn record_opened(url: &str) {
    OPENED.lock().unwrap().push(url.to_owned());
}

/// A page whose player only a browser runs: reelgene opens it there with a
/// token, and lists (never queues) what the extension sends back with it.
#[test]
fn a_page_with_no_video_is_opened_in_the_browser_and_its_finds_are_listed() {
    use reelgene_app::handoff::{Link as Handed, Offer, Valid};
    let env = env("browser-page");
    let mut h = window(&env, english());
    h.state_mut().gui().open_url = record_opened;
    let base = serve(HashMap::from([
        ("/watch/42", b"<html><body>a player built by scripts</body></html>".to_vec()),
        (
            "/v/abc/index.m3u8",
            b"#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:5.000,\nabc0.ts\n#EXTINF:5.000,\nabc1.ts\n#EXT-X-ENDLIST\n"
                .to_vec(),
        ),
        ("/v/abc/abc0.ts", ts_piece(1)),
        ("/v/abc/abc1.ts", ts_piece(2)),
    ]));
    let page = format!("{base}/watch/42");
    h.get_by_role(egui::accesskit::Role::TextInput).focus();
    settle(&mut h);
    h.get_by_role(egui::accesskit::Role::TextInput)
        .type_text(&page);
    settle(&mut h);
    h.get_by_label(EN.add).click();
    // Without the extension set up, the row says where to set it up.
    until(&mut h, "the page to be found wanting", |h| {
        h.query_by_label(EN.needs_extension).is_some()
    });
    h.state_mut()
        .desktop
        .set_browser_state(super::desktop::BrowserState {
            status: Some(Ok(reelgene_app::browser::Status {
                extension_dir: env.dir.join("browser-extension"),
                extension_current: true,
                browsers: vec![("Chromium", reelgene_app::browser::Registration::Here)],
            })),
            busy: false,
        });
    settle(&mut h);
    let _ = h.get_by_label(EN.page_no_video);

    h.get_by_label(EN.open_in_browser).click();
    settle(&mut h);
    let opened = OPENED
        .lock()
        .unwrap()
        .pop()
        .expect("the browser was asked to open it");
    let (link, token) = opened.split_once("#reelgene-").unwrap();
    assert_eq!(link, page, "the page itself, the token in its fragment");
    let _ = h.get_by_label(EN.page_waiting);

    let offer = |token: &str| {
        Valid::Offer(Offer {
            token: token.to_owned(),
            title: Some("A video".into()),
            links: vec![Handed {
                url: Url::parse(&format!("{base}/v/abc/index.m3u8?sig=x")).unwrap(),
                title: None,
                headers: vec![("Referer".into(), page.clone())],
            }],
        })
    };
    let handler = h.state_mut().desktop.handoff();
    let refused = handler(offer(&"0".repeat(32)));
    assert!(!refused.ok, "a token not issued here");
    assert!(handler(offer(token)).ok);
    until(&mut h, "the find to be listed", |h| {
        h.query_by_label_contains("A video · 0:10").is_some()
    });
    assert!(
        h.query_by_label(EN.page_waiting).is_none(),
        "the page's row gave way"
    );
    assert!(
        h.state_mut().gui().model.jobs.is_empty(),
        "listed, not queued"
    );

    // The row's own Add, after the one beside the link field.
    h.get_all_by_label(EN.add).last().unwrap().click();
    until(&mut h, "it to be queued", |h| {
        h.state()
            .gui
            .as_ref()
            .is_some_and(|g| !g.model.jobs.is_empty())
    });
    let jobs = &h.state_mut().gui().model.jobs;
    assert_eq!(jobs[0].title, "A video", "named as the page names it");
}

#[test]
fn a_copied_playlist_is_one_row_that_opens_its_window() {
    let env = env("pasted-copied");
    let mut h = window(&env, english());
    h.state_mut().gui().read_clipboard = test_clipboard;
    copy(&pasted_playlist());
    // What the clipboard watcher sends for a playlist's text.
    let _ = h.state_mut().desktop.tx.send(Msg::PlaylistCopied);
    h.state_mut().desktop.wake();
    settle(&mut h);
    let _ = h.get_by_label("Detected links (1)");
    let _ = h.get_by_label(EN.playlist_copied);
    h.get_by_label(EN.playlist_open).click();
    settle(&mut h);
    let _ = h.get_by_label_contains("2 pieces");
    assert!(h.query_by_label(EN.playlist_copied).is_none());

    // Relative links cannot be followed from a pasted copy: said, not added.
    copy("#EXTM3U\n#EXTINF:5,\nabc0.ts\n#EXT-X-ENDLIST\n");
    h.get_by_label(EN.paste_from_clipboard).click();
    settle(&mut h);
    let _ = h.get_by_label_contains("browser extension");
    assert!(
        egui_kittest::kittest::NodeT::accesskit_node(&h.get_by_label(EN.paste_add)).is_disabled(),
        "nothing to add"
    );

    // A web page typed for its Referer must be one.
    copy(&pasted_playlist());
    h.get_by_label(EN.paste_from_clipboard).click();
    settle(&mut h);
    retype(&mut h, EN.paste_referer_help, "not a page");
    let _ = h.get_by_label(EN.paste_referer_bad);
    assert!(
        egui_kittest::kittest::NodeT::accesskit_node(&h.get_by_label(EN.paste_add)).is_disabled()
    );
}

#[test]
fn detected_links_are_listed_and_web_pages_are_not() {
    let env = env("grab");
    let mut h = window(&env, english());
    let links = detect::find_links(
        "https://cdn.example/a.m3u8 http://192.168.1.1/x.mp4 https://site.example/some/page",
    );
    // Through the desktop, as the clipboard watcher delivers them.
    h.state_mut().desktop.links(links);
    settle(&mut h);
    let _ = h.get_by_label("Detected links (2)");
    let _ = h.get_by_label(EN.private_link);
    assert!(
        h.query_by_label_contains("some/page").is_none(),
        "no resolver claims a plain page"
    );

    h.get_by_label(EN.dismiss_all).click();
    settle(&mut h);
    assert!(h.query_by_label_contains("Detected links").is_none());
}

/// Many sites tell their videos apart by the query alone.
#[test]
fn only_the_very_link_queued_is_not_listed_again() {
    let env = env("grab-query");
    let mut h = window(&env, english());
    let link = |n: u8| format!("https://cdn.example/play.m3u8?id={n}");
    let mut job = job_row(1, "The first", 1);
    job.source_id = reelgene_core::net::fingerprint(&Url::parse(&link(1)).unwrap());
    h.state_mut().gui().model.jobs = vec![job];
    let copied = format!("{} {}", link(1), link(2));
    h.state_mut().desktop.links(detect::find_links(&copied));
    settle(&mut h);
    let listed = &h.state_mut().gui().grabbed;
    let listed: Vec<&str> = listed.iter().map(|g| g.link.url.as_str()).collect();
    assert_eq!(listed, [link(2)]);
}

#[test]
fn copied_links_wait_to_be_added_and_a_ts_piece_says_so() {
    let env = env("grab-wait");
    let mut h = window(&env, english());
    h.state_mut().desktop.links(detect::find_links(
        "https://cdn.example/v/abc/index.m3u8 https://cdn.example/v/abc/abc2.ts?auth_key=1-2-0-ff",
    ));
    settle(&mut h);
    let _ = h.get_by_label("Detected links (2)");
    let _ = h.get_by_label(EN.piece);
    std::thread::sleep(Duration::from_millis(200));
    h.run_steps(5);
    assert!(
        env.rt.block_on(env.engine.snapshot()).unwrap().is_empty(),
        "copying a link is not asking for it"
    );
}

#[test]
fn a_single_videos_name_has_a_field_of_its_own() {
    let env = env("single-name");
    let mut h = window(&env, english());
    h.get_by_label(EN.settings).click();
    settle(&mut h);
    assert_eq!(field_value(&h, EN.naming_single_help), "{title}");
    retype(&mut h, EN.naming_single_help, "{series}/{title}");
    h.get_by_label(EN.save).click();
    settle(&mut h);
    assert_eq!(
        h.state_mut().gui().settings.single_template,
        "{series}/{title}"
    );

    // Used from the next link on.
    type_link(&mut h, &format!("{}/show/ep01/index.m3u8", env.base));
    h.get_by_label(EN.start).click();
    until(&mut h, "the download to finish", |h| {
        h.query_by_label_contains(EN.done).is_some()
    });
    let file = env.dir.join("downloads").join("ep01").join("ep01.ts");
    assert_eq!(std::fs::read(file).unwrap(), b"video");
}

#[test]
fn settings_are_saved_to_the_file_and_take_effect() {
    let env = env("settings");
    let mut h = window(&env, english());
    h.get_by_label(EN.settings).click();
    settle(&mut h);
    h.get_by_label(EN.section_behaviour).click();
    settle(&mut h);
    // Scroll first, as a person would, should the page not fit.
    h.get_by_label(EN.ask_quality).scroll_to_me();
    settle(&mut h);
    h.get_by_label(EN.ask_quality).click();
    settle(&mut h);
    h.get_by_label(EN.notify).scroll_to_me();
    settle(&mut h);
    h.get_by_label(EN.notify).click();
    settle(&mut h);
    h.get_by_label(EN.save).click();
    settle(&mut h);
    assert!(h.state_mut().gui().settings.ask_quality);
    assert!(
        !h.state_mut().gui().settings.notify,
        "notifications are on until turned off"
    );
    let saved = std::fs::read_to_string(env.dir.join("settings.json")).unwrap();
    assert!(saved.contains("\"ask_quality\": true"), "{saved}");
    assert!(saved.contains("\"notify\": false"), "{saved}");
    assert!(h.query_by_label(EN.save).is_none(), "the dialog closed");
}

#[test]
fn an_unusable_proxy_cannot_be_saved() {
    let env = env("proxy");
    let mut h = window(&env, english());
    h.get_by_label(EN.settings).click();
    settle(&mut h);
    h.get_by_label(EN.section_connections).click();
    settle(&mut h);
    let field = || egui::accesskit::Role::TextInput;
    h.get_by_role_and_label(field(), EN.proxy).scroll_to_me();
    settle(&mut h);
    let input = h.get_by_role_and_label(field(), EN.proxy);
    input.focus();
    // No host yet: not a proxy.
    input.type_text("socks5h://");
    settle(&mut h);
    let _ = h.get_by_label(EN.proxy_bad);
    assert!(
        egui_kittest::kittest::NodeT::accesskit_node(&h.get_by_label(EN.save)).is_disabled(),
        "a proxy that does not parse would stop every download"
    );

    let input = h.get_by_role_and_label(field(), EN.proxy);
    input.focus();
    input.type_text("127.0.0.1:1080");
    settle(&mut h);
    assert!(h.query_by_label(EN.proxy_bad).is_none());
    h.get_by_label(EN.save).click();
    settle(&mut h);
    assert_eq!(
        h.state_mut().gui().settings.proxy,
        "socks5h://127.0.0.1:1080"
    );
}

/// Its unit shows before anything is typed, switched off too (Roger,
/// 2026-12-06: "No limit" alone said nothing of MB/s).
#[test]
fn a_speed_limit_is_typed_in_mb_and_kept_in_kb() {
    let env = env("limit");
    let mut h = window(&env, english());
    h.get_by_label(EN.settings).click();
    settle(&mut h);
    h.get_by_label(EN.section_connections).click();
    settle(&mut h);
    use egui::accesskit::Role;
    use egui_kittest::kittest::NodeT;
    let value = |h: &Harness<'static, State>| {
        h.get_by_role_and_label(Role::SpinButton, EN.speed_limit)
            .accesskit_node()
            .value()
            .unwrap_or_default()
    };
    assert_eq!(value(&h), "5.0 MB/s", "off, with its unit");
    let switch = |h: &Harness<'static, State>| {
        h.get_by_role_and_label(Role::CheckBox, EN.speed_limit)
            .click();
    };
    switch(&h);
    settle(&mut h);
    // As a screen reader sets it: dragging and typing end in the same value.
    h.get_by_role_and_label(Role::SpinButton, EN.speed_limit)
        .set_value_accesskit(2.5);
    settle(&mut h);
    assert_eq!(value(&h), "2.5 MB/s");
    h.get_by_label(EN.save).click();
    settle(&mut h);
    assert_eq!(h.state_mut().gui().settings.speed_limit, 2500);

    // Opened again it shows the limit saved; switched off, it saves none.
    h.get_by_label(EN.settings).click();
    settle(&mut h);
    h.get_by_label(EN.section_connections).click();
    settle(&mut h);
    assert_eq!(value(&h), "2.5 MB/s");
    switch(&h);
    settle(&mut h);
    h.get_by_label(EN.save).click();
    settle(&mut h);
    assert_eq!(h.state_mut().gui().settings.speed_limit, 0);
}

#[test]
fn outside_the_download_hours_the_window_says_it_is_waiting() {
    use reelgene_app::schedule::held_now;
    let env = env("hours");
    // An hour that is not now, whatever the clock says.
    let hours = (0..24u8)
        .map(|h| [h, (h + 1) % 24])
        .find(|&h| held_now(Some(h)))
        .unwrap();
    let settings = Settings {
        schedule: Some(hours),
        ..english()
    };
    let mut h = window(&env, settings);
    let badge = (EN.held)(hours[0], hours[1]);
    until(&mut h, "the waiting badge", |h| {
        h.query_by_label(&badge).is_some()
    });
}

/// One job of `episodes` queued episodes, the last of them failed.
fn job_row(id: i64, title: &str, episodes: i64) -> super::model::JobRow {
    use reelgene_core::engine::{EpisodeId, JobId, Status};
    super::model::JobRow {
        id: JobId(id),
        title: title.into(),
        note: Default::default(),
        items: reelgene_core::resolver::Items::Episodes,
        source_id: 0,
        out_dir: "/videos".into(),
        episodes: (1..=episodes)
            .map(|i| super::model::EpRow {
                id: EpisodeId(id * 100_000 + i),
                index: i,
                title: format!("Episode {i}"),
                status: if i == episodes && i > 1 {
                    Status::Failed {
                        error: reelgene_core::failure::Failure::new(
                            reelgene_core::failure::FailureKind::File,
                            "gone",
                        ),
                    }
                } else {
                    Status::Queued
                },
                progress: None,
                notice: None,
                changed: -10.0,
            })
            .collect(),
        born: -10.0,
    }
}

/// A page's title is often longer than the window. It pushed every card's
/// buttons out past the right edge, where nothing could reach them.
#[test]
fn a_long_title_leaves_the_buttons_in_the_window() {
    for width in [480.0f32, 560.0, 900.0, 1400.0] {
        let env = env("long-title");
        let builder = Harness::builder().with_size([width, 640.0]);
        let mut h = open_with(builder, desktop(&env, english(), false));
        let long = "A walk along the river in spring ".repeat(8);
        h.state_mut().gui().model.jobs = vec![job_row(1, "Short", 3), job_row(2, &long, 3)];
        settle(&mut h);
        for label in [EN.remove, EN.open_folder, EN.pause, EN.resume] {
            for button in h.get_all_by_label(label) {
                let rect = button.rect();
                assert!(rect.right() <= width, "at {width}: {label} at {rect}");
            }
        }
        // The failed count and the first button side by side.
        let failed = (EN.job_failed)(1);
        let badges: Vec<_> = h.get_all_by_label(&failed).map(|b| b.rect()).collect();
        assert_eq!(badges.len(), 2, "at {width}");
        for badge in badges {
            let hidden = h
                .get_all_by_label(EN.pause)
                .map(|b| b.rect())
                .any(|b| b.intersects(badge));
            assert!(!hidden, "at {width}: the failed count is under a button");
        }
    }
}

/// Drawing every row of a long queue on every frame made the window crawl.
#[test]
fn only_the_rows_in_sight_are_drawn_and_the_rest_keep_their_place() {
    let env = env("long-queue");
    let builder = Harness::builder().with_size([900.0, 640.0]);
    let mut h = open_with(builder, desktop(&env, english(), false));
    let height = |h: &Harness<'static, State>, job: i64| {
        let id = egui::Id::unique(("card-height", job));
        let kept: Option<(usize, f32)> = h.ctx.data(|d| d.get_temp(id));
        kept.expect("a card seen").1
    };
    let drawn = |h: &Harness<'static, State>| h.query_all_by_label(EN.remove).count();
    let scroll = |h: &mut Harness<'static, State>, by: f32| {
        h.hover_at(egui::pos2(450.0, 400.0));
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, by),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: Default::default(),
        });
        h.run_steps(40);
    };

    let mut jobs: Vec<_> = (1..=20).map(|i| job_row(i, "Show", 100)).collect();
    jobs.push(job_row(21, "The end", 4));
    h.state_mut().gui().model.jobs = jobs;
    settle(&mut h);
    assert!(drawn(&h) < 40, "{} rows drawn of 2000", drawn(&h));
    assert!(h.query_by_label("The end").is_none(), "out of sight");

    // To the very end, past every row that was never drawn.
    scroll(&mut h, -1e6);
    let end = h.get_by_label("Episode 4").rect();
    assert!(end.bottom() < 640.0, "the last row is in the window: {end}");
    assert!(drawn(&h) < 40, "{} rows drawn of 2000", drawn(&h));
    // The card before it, its first rows skipped, is as high as the first
    // one, its last rows skipped, and as every row together would be.
    let row = 38.0;
    assert_eq!(height(&h, 20), height(&h, 1));
    assert_eq!(height(&h, 1) - height(&h, 21), 96.0 * row);
    // One that changes while it is far above the window is measured right.
    h.state_mut().gui().model.jobs[0].episodes.pop();
    h.run_steps(5);
    assert_eq!(height(&h, 1) - height(&h, 21), 95.0 * row);

    // And back: nothing moved.
    scroll(&mut h, 1e6);
    assert!(h.query_by_label("Episode 5").is_some());
    assert!(h.query_by_label("The end").is_none());
}

#[test]
fn the_counts_never_run_into_the_badge_beside_them() {
    for width in [480.0f32, 520.0, 560.0, 900.0] {
        let env = env("counts");
        let builder = Harness::builder().with_size([width, 320.0]);
        let mut h = open_with(builder, desktop(&env, english(), false));
        let mut job = job_row(1, "Show", 12);
        // The speed takes its part of the bar too.
        let (id, ep) = (job.id, &mut job.episodes[0]);
        ep.status = reelgene_core::engine::Status::Downloading;
        ep.progress = Some(reelgene_core::engine::Progress {
            job: id,
            episode: ep.id,
            bytes: 1_000_000,
            total: Some(4_000_000),
            segments: None,
            speed: 3_500_000.0,
        });
        h.state_mut().gui().model.jobs = vec![job];
        settle(&mut h);
        let counts = h.get_by_label_contains("downloading ·").rect();
        let badge = h.get_by_label(EN.no_ffmpeg).rect();
        assert!(
            counts.right() < badge.left(),
            "at {width}: {counts} runs into {badge}"
        );
    }
}

#[test]
fn the_toolbar_fits_and_names_the_settings_where_it_can() {
    // The least window, one in between, the usual one.
    for (width, named) in [(480.0, false), (560.0, false), (900.0, true)] {
        let env = env("toolbar");
        let builder = Harness::builder().with_size([width, 320.0]);
        let mut h = open_with(builder, desktop(&env, english(), false));
        settle(&mut h);
        let themes = h
            .query_by_label(EN.to_light)
            .or_else(|| h.query_by_label(EN.to_dark))
            .expect("the theme button");
        let row = [
            h.get_by_label(EN.clear_done).rect(),
            h.get_by_label(EN.watch_clipboard).rect(),
            themes.rect(),
            h.get_by_label(EN.settings).rect(),
        ];
        for (a, b) in row.iter().zip(&row[1..]) {
            assert!(a.right() < b.left(), "at {width}: {a} and {b} overlap");
        }
        assert!(row[3].right() <= width, "at {width}: {}", row[3]);
        assert_eq!(row[3].width() > 40.0, named, "at {width}: {}", row[3]);
    }
}

static TUTORIALS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn record_tutorial(url: &str) {
    TUTORIALS.lock().unwrap().push(url.to_owned());
}

#[test]
fn the_tutorial_is_written_out_and_opened_in_the_browser() {
    let env = env("tutorial");
    let mut h = window(&env, english());
    h.state_mut().gui().open_url = record_tutorial;
    settle(&mut h);
    // An empty queue offers it in the middle, the status bar always.
    let buttons = h.query_all_by_label(EN.tutorial).count();
    assert_eq!(buttons, 2);
    for nth in 0..buttons {
        h.query_all_by_label(EN.tutorial).nth(nth).unwrap().click();
        settle(&mut h);
        let page = TUTORIALS.lock().unwrap().pop().expect("a page opened");
        assert!(std::fs::read_to_string(&page).unwrap().contains("</html>"));
        let _ = h.get_by_label(&(EN.tutorial_opened)(&page));
        h.state_mut().gui().toasts.clear();
        settle(&mut h);
    }
}

#[test]
fn the_status_bar_offers_the_tutorial_only_where_it_fits() {
    // The other one is in the middle of the empty queue.
    for (width, buttons) in [(480.0, 1), (900.0, 2)] {
        let env = env("status-bar");
        let builder = Harness::builder().with_size([width, 480.0]);
        let mut h = open_with(builder, desktop(&env, english(), false));
        settle(&mut h);
        let mut offered: Vec<_> = h
            .query_all_by_label(EN.tutorial)
            .map(|n| n.rect())
            .collect();
        assert_eq!(offered.len(), buttons, "at {width}");
        offered.sort_by(|a, b| a.top().total_cmp(&b.top()));
        let counts = h.get_by_label_contains("downloading ·").rect();
        let ffmpeg = h.get_by_label(EN.no_ffmpeg).rect();
        assert!(counts.right() < ffmpeg.left(), "at {width}");
        if let [_, bar] = offered[..] {
            assert!(counts.right() < bar.left() && bar.right() < ffmpeg.left());
        }
    }
}

#[test]
fn the_toolbar_switches_the_theme_and_remembers_it() {
    let env = env("theme");
    let mut h = window(&env, english());
    settle(&mut h);
    let (button, wanted, theme) = if h.query_by_label(EN.to_light).is_some() {
        (EN.to_light, "light", egui::Theme::Light)
    } else {
        (EN.to_dark, "dark", egui::Theme::Dark)
    };
    h.get_by_label(button).click();
    settle(&mut h);
    assert_eq!(h.state_mut().gui().settings.theme, wanted);
    assert_eq!(h.ctx.theme(), theme);
    let saved = std::fs::read_to_string(env.dir.join("settings.json")).unwrap();
    assert!(
        saved.contains(&format!("\"theme\": \"{wanted}\"")),
        "{saved}"
    );
    assert!(
        h.query_by_label(button).is_none(),
        "the button now offers the other one"
    );
}

#[cfg(unix)]
#[test]
fn ffmpeg_put_in_the_tools_folder_is_found_without_a_restart() {
    use std::os::unix::fs::PermissionsExt;
    let env = env("ffmpeg-tools");
    let mut h = window(&env, english());
    h.get_by_label(EN.settings).click();
    settle(&mut h);
    // No ffmpeg: what to do, and where.
    let _ = h.get_by_label_contains("MP4 needs ffmpeg");
    let tools = env.dir.join("tools");
    let _ = h.get_by_label(&tools.display().to_string());

    // The user drops one in and asks again.
    std::fs::create_dir_all(&tools).unwrap();
    let ffmpeg = tools.join("ffmpeg");
    std::fs::write(
        &ffmpeg,
        "#!/bin/sh\necho 'ffmpeg version 7.1 Copyright (c) the FFmpeg developers'\n",
    )
    .unwrap();
    std::fs::set_permissions(&ffmpeg, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Below the naming rows: scrolled to, as a person would.
    h.get_by_label(EN.check_again).scroll_to_me();
    settle(&mut h);
    h.get_by_label(EN.check_again).click();
    until(&mut h, "the news that ffmpeg is there", |h| {
        h.query_by_label_contains("ffmpeg 7.1 found").is_some()
    });
    let _ = h.get_by_label_contains("Uses ffmpeg 7.1");
    h.get_by_label(EN.cancel).click();
    settle(&mut h);
    assert!(
        h.query_by_label(EN.no_ffmpeg).is_none(),
        "the status bar knows too"
    );
    let _ = h.get_by_label("ffmpeg 7.1");
}

#[test]
fn the_yt_dlp_page_says_what_is_missing_and_what_may_run() {
    let env = env("yt-dlp-page");
    let settings = Settings {
        // Named but absent, so a yt-dlp on this machine's PATH is not found.
        yt_dlp: Some(env.dir.join("no-yt-dlp")),
        ..english()
    };
    let mut h = window(&env, settings);
    h.get_by_label(EN.settings).click();
    settle(&mut h);
    h.get_by_label(EN.section_tools).click();
    until(&mut h, "yt-dlp looked for", |h| {
        h.query_by_label(EN.yt_missing).is_some()
    });
    let _ = h.get_by_label(EN.yt_fetch);
    assert!(h.query_by_label(EN.yt_check).is_none(), "nothing to check");
    let _ =
        h.get_by_label_contains("AC0C BBE6 848D 6A87 3464\nAF4E 57CF 6593 3B5A 7581 (built in)");

    // Below the fold: the page scrolls.
    h.get_by_label(EN.yt_unofficial).scroll_to_me();
    settle(&mut h);
    h.get_by_label(EN.yt_unofficial).click();
    settle(&mut h);
    h.get_by_label(EN.save).click();
    settle(&mut h);
    let saved = Settings::load(&env.dir.join("settings.json")).0;
    assert!(saved.yt_dlp_unofficial);
    assert!(
        h.state().desktop.yt_dlp.config().allow_unofficial,
        "the resolver hears at once"
    );
}

#[test]
fn cookies_are_imported_replaced_and_removed_from_the_tools_page() {
    let env = env("cookies");
    let mut h = window(&env, english());
    h.get_by_label(EN.settings).click();
    settle(&mut h);
    h.get_by_label(EN.section_tools).click();
    until(&mut h, "cookies looked for", |h| {
        h.query_by_label(EN.cookies_none).is_some()
    });
    h.get_by_label(EN.cookies_import).scroll_to_me();
    settle(&mut h);
    assert!(
        h.query_by_label(EN.cookies_remove).is_none(),
        "nothing to remove"
    );
    let _ = h.get_by_label(EN.cookies_how);

    // What the system dialog sends back once a file is chosen.
    let exported = env.dir.join("cookies.txt");
    std::fs::write(
        &exported,
        "# Netscape HTTP Cookie File\n.site.example\tTRUE\t/\tTRUE\t0\tSID\tsecret\n",
    )
    .unwrap();
    let _ = h
        .state_mut()
        .desktop
        .tx
        .send(Msg::Picked(Field::Cookies, exported.clone()));
    // The toast and the status line come from different threads (opening
    // Settings started a refresh that may read the jar first), and a toast
    // lasts only 20 test steps: so a toast is remembered once seen, and both
    // are waited for (`&`, not `&&`, so the toast is looked at every step).
    // Checking it after the line alone was flaky on CI.
    let seen = std::cell::Cell::new(false);
    let said = |h: &Harness<'static, State>, text: &str| {
        let now = h
            .state()
            .gui
            .as_ref()
            .is_some_and(|g| g.toasts.iter().any(|t| t.text == text && !t.error));
        seen.set(seen.get() || now);
        seen.get()
    };
    until(
        &mut h,
        "cookies imported, and says to delete the export",
        |h| {
            said(h, EN.cookies_imported)
                & h.query_by_label_contains("1 cookies for site.example (imported ")
                    .is_some()
        },
    );
    let _ = h.get_by_label(EN.cookies_replace);
    let jar = h.state().desktop.yt_dlp.config().cookies.unwrap();
    assert!(jar.has(), "kept at once, without Save");

    seen.set(false);
    h.get_by_label(EN.cookies_remove).click();
    until(&mut h, "cookies removed, and says so", |h| {
        said(h, EN.cookies_removed) & h.query_by_label(EN.cookies_none).is_some()
    });
    assert!(!jar.has());
}

#[cfg(unix)]
#[test]
fn an_ffmpeg_picked_from_a_file_is_imported_and_used() {
    use std::os::unix::fs::PermissionsExt;
    let env = env("ffmpeg-import");
    let mut h = window(&env, english());
    h.get_by_label(EN.settings).click();
    settle(&mut h);
    h.get_by_label(EN.section_tools).click();
    settle(&mut h);
    let _ = h.get_by_label(EN.ff_import);
    let _ = h.get_by_label(EN.yt_import);
    let program = env.dir.join("downloaded").join("ffmpeg");
    std::fs::create_dir_all(program.parent().unwrap()).unwrap();
    std::fs::write(&program, "#!/bin/sh\necho 'ffmpeg version 7.1'\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _ = h
        .state_mut()
        .desktop
        .tx
        .send(Msg::Picked(Field::FfmpegFile, program));
    until(&mut h, "imported and in use", |h| {
        h.query_by_label_contains("Uses ffmpeg 7.1").is_some()
    });
    let tools = h.state_mut().gui().tools_dir();
    assert!(tools.join("ffmpeg").exists());
}

#[test]
fn an_archive_is_never_taken_as_the_ffmpeg_program() {
    let env = env("ffmpeg-archive");
    let mut h = window(&env, english());
    h.get_by_label(EN.settings).click();
    settle(&mut h);
    h.get_by_label(EN.section_tools).click();
    settle(&mut h);
    // Picked with the program's Browse…, it is imported instead: this one
    // is no zip at all, so the import says so, and the field stays empty.
    let archive = env.dir.join("FFmpeg-n8.1.3.zip");
    std::fs::write(&archive, "not a zip").unwrap();
    let _ = h
        .state_mut()
        .desktop
        .tx
        .send(Msg::Picked(Field::Ffmpeg, archive.clone()));
    until(&mut h, "imported, not set", |h| {
        h.query_by_label_contains("the ffmpeg archive").is_some()
    });
    assert!(h.query_by_label(EN.ffmpeg_is_archive).is_none());
    // Typed, it cannot be saved.
    h.get_by_role_and_label(egui::accesskit::Role::TextInput, EN.ffmpeg)
        .scroll_to_me();
    settle(&mut h);
    retype(&mut h, EN.ffmpeg, &archive.display().to_string());
    let _ = h.get_by_label(EN.ffmpeg_is_archive);
    assert!(egui_kittest::kittest::NodeT::accesskit_node(&h.get_by_label(EN.save)).is_disabled());
}

/// An archive an older version saved as ffmpeg greys Save on every page:
/// the page being edited says so and leads to where it is.
#[test]
fn a_greyed_save_says_which_page_holds_the_reason() {
    let env = env("save-blocked");
    let archive = env.dir.join("FFmpeg-n8.1.3.zip");
    let mut h = window(
        &env,
        Settings {
            ffmpeg: Some(archive),
            ..english()
        },
    );
    h.get_by_label(EN.settings).click();
    settle(&mut h);
    // On the first page, nothing of ffmpeg in sight.
    assert!(h.query_by_label(EN.ffmpeg_is_archive).is_none());
    let blocked = (EN.save_blocked)(EN.section_tools);
    let _ = h.get_by_label(&blocked);
    assert!(egui_kittest::kittest::NodeT::accesskit_node(&h.get_by_label(EN.save)).is_disabled());

    h.get_by_label(EN.go_there).click();
    settle(&mut h);
    let _ = h.get_by_label(EN.ffmpeg_is_archive);
    assert!(h.query_by_label(EN.go_there).is_none(), "already there");
    let field = h.get_by_role_and_label(egui::accesskit::Role::TextInput, EN.ffmpeg);
    field.scroll_to_me();
    field.focus();
    h.run_steps(2);
    h.key_combination_modifiers(egui::Modifiers::COMMAND, &[egui::Key::A]);
    h.key_press(egui::Key::Backspace);
    settle(&mut h);
    assert_eq!(field_value(&h, EN.ffmpeg), "");
    assert!(h.query_by_label(&blocked).is_none());
    assert!(!egui_kittest::kittest::NodeT::accesskit_node(&h.get_by_label(EN.save)).is_disabled());
}

#[test]
fn a_yt_dlp_mirror_is_checked_as_typed_and_used_once_saved() {
    let env = env("yt-source");
    let mut h = window(&env, english());
    h.get_by_label(EN.settings).click();
    settle(&mut h);
    h.get_by_label(EN.section_tools).click();
    settle(&mut h);
    h.get_by_role_and_label(egui::accesskit::Role::TextInput, EN.yt_source)
        .scroll_to_me();
    settle(&mut h);
    retype(&mut h, EN.yt_source, "mirror.example");
    let _ = h.get_by_label(EN.yt_source_bad);
    assert!(egui_kittest::kittest::NodeT::accesskit_node(&h.get_by_label(EN.save)).is_disabled());
    retype(&mut h, EN.yt_source, "https://mirror.example/yt-dlp");
    assert!(h.query_by_label(EN.yt_source_bad).is_none());
    h.get_by_label(EN.save).click();
    settle(&mut h);
    let source = h.state().desktop.yt_dlp.config().source;
    assert_eq!(
        source.as_str(),
        "https://mirror.example/yt-dlp/",
        "used at once"
    );
}

#[test]
fn ffmpeg_not_found_leads_to_where_it_is_fetched() {
    let env = env("ffmpeg-badge");
    let mut h = window(&env, english());
    h.get_by_label(EN.no_ffmpeg).click();
    settle(&mut h);
    let _ = h.get_by_label(EN.ff_about);
    let _ = h.get_by_label(EN.ff_missing);
    let _ = h.get_by_label(EN.get_ffmpeg);
}

/// What a text field holds.
fn field_value(h: &Harness<'static, State>, label: &str) -> String {
    let node = h.get_by_role_and_label(egui::accesskit::Role::TextInput, label);
    egui_kittest::kittest::NodeT::accesskit_node(&node)
        .value()
        .unwrap_or_default()
}

/// Replace what a text field holds, as a person would: select all, type.
fn retype(h: &mut Harness<'static, State>, label: &str, text: &str) {
    let field = h.get_by_role_and_label(egui::accesskit::Role::TextInput, label);
    field.focus();
    h.run_steps(2);
    h.key_combination_modifiers(egui::Modifiers::COMMAND, &[egui::Key::A]);
    h.run_steps(2);
    h.get_by_role_and_label(egui::accesskit::Role::TextInput, label)
        .type_text(text);
    settle(h);
}

#[test]
fn the_tools_folder_shows_where_it_is_and_takes_ffmpeg_along() {
    let env = env("tools-move");
    let mut h = window(&env, english());
    let old = h.state_mut().gui().tools_dir();
    std::fs::create_dir_all(&old).unwrap();
    let exe = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    std::fs::write(old.join(exe), "a stand-in ffmpeg").unwrap();
    h.get_by_label(EN.settings).click();
    settle(&mut h);
    h.get_by_label(EN.section_tools).click();
    settle(&mut h);
    assert_eq!(field_value(&h, EN.tools_folder), old.display().to_string());
    assert!(
        h.query_by_label(EN.reset_default).is_none(),
        "nothing to reset while it is the default"
    );

    let new = env.dir.join("my tools");
    retype(&mut h, EN.tools_folder, &new.display().to_string());
    let _ = h.get_by_label(EN.tools_made_on_fetch);
    let _ = h.get_by_label(EN.reset_default);
    let carry = (EN.tools_move)(&old.display().to_string());
    let _ = h.get_by_label(&carry);
    h.get_by_label(EN.save).click();
    until(&mut h, "ffmpeg moved", |_| new.join(exe).exists());
    assert!(!old.join(exe).exists());
    until(&mut h, "and said so", |h| {
        let said = (EN.tools_moved)(&new.display().to_string());
        let toasts = &h.state().gui.as_ref().unwrap().toasts;
        toasts.iter().any(|t| t.text == said)
    });
    let saved = Settings::load(&env.dir.join("settings.json")).0;
    assert_eq!(saved.tools_dir, Some(new.clone()));

    // Back to the default: saved as no setting at all.
    h.get_by_label(EN.settings).click();
    settle(&mut h);
    h.get_by_label(EN.section_tools).click();
    settle(&mut h);
    h.get_by_label(EN.reset_default).click();
    settle(&mut h);
    h.get_by_label(EN.save).click();
    until(&mut h, "moved back", |_| old.join(exe).exists());
    let saved = Settings::load(&env.dir.join("settings.json")).0;
    assert_eq!(saved.tools_dir, None);
}

#[test]
fn a_typed_download_folder_that_cannot_be_one_is_not_saved() {
    let env = env("folder-typed");
    let mut h = window(&env, english());
    h.get_by_label(EN.settings).click();
    settle(&mut h);
    assert_eq!(
        field_value(&h, EN.folder),
        env.dir.join("downloads").display().to_string(),
        "the folder in use, editable"
    );
    retype(&mut h, EN.folder, "videos");
    let _ = h.get_by_label(EN.tools_not_absolute);
    assert!(
        egui_kittest::kittest::NodeT::accesskit_node(&h.get_by_label(EN.save)).is_disabled(),
        "a relative folder is not silently dropped"
    );
    let file = env.dir.join("a file.txt");
    std::fs::write(&file, "not a folder").unwrap();
    retype(&mut h, EN.folder, &file.display().to_string());
    let _ = h.get_by_label(EN.folder_is_a_file);
    let videos = env.dir.join("videos");
    retype(&mut h, EN.folder, &videos.display().to_string());
    let _ = h.get_by_label(EN.folder_made_on_download);
    h.get_by_label(EN.save).click();
    settle(&mut h);
    assert_eq!(h.state_mut().gui().settings.download_dir, Some(videos));
}

#[test]
fn a_tools_folder_among_downloads_cannot_be_saved() {
    let env = env("tools-folder");
    let mut h = window(&env, english());
    h.get_by_label(EN.settings).click();
    settle(&mut h);
    h.get_by_label(EN.section_tools).click();
    settle(&mut h);
    let downloads = env.dir.join("downloads").join("tools");
    retype(&mut h, EN.tools_folder, &downloads.display().to_string());
    let _ = h.get_by_label(EN.tools_in_download_folder);
    assert!(
        egui_kittest::kittest::NodeT::accesskit_node(&h.get_by_label(EN.save)).is_disabled(),
        "downloaded files could land beside the programs"
    );
    h.get_by_label(EN.save).click();
    settle(&mut h);
    let saved = Settings::load(&env.dir.join("settings.json")).0;
    assert_eq!(
        saved.tools_dir, None,
        "Save is off while the folder is refused"
    );
}

#[test]
fn a_video_in_several_qualities_is_queued_with_the_quality_told_not_asked() {
    let env = env("quality-told");
    let mut h = window(&env, english());
    type_link(&mut h, &format!("{}/multi/master.m3u8", env.base));
    until(&mut h, "queued, with its quality said", |h| {
        h.query_by_label_contains("Added: multi (1080p · about")
            .is_some()
    });
    assert!(
        h.query_by_label(EN.all_qualities).is_none(),
        "nothing asked"
    );
    // And on the job's row, for as long as it is there.
    until(&mut h, "the row's quality", |h| {
        h.query_all_by_label_contains("1080p · about").count() >= 2
    });
    let jobs = env.rt.block_on(env.engine.snapshot()).unwrap();
    assert_eq!(jobs[0].note.height, Some(1080), "kept with the job");

    // The settings' quality decides which: told as such.
    let smaller = Settings {
        quality: "480".into(),
        ..english()
    };
    let env = super::tests::env("quality-told-480");
    let mut h = window(&env, smaller);
    type_link(&mut h, &format!("{}/multi/master.m3u8", env.base));
    until(&mut h, "the smaller one", |h| {
        h.query_by_label_contains("Added: multi (360p").is_some()
    });
}

#[test]
fn all_qualities_are_ticked_and_unticked_with_one_box() {
    let env = env("all-qualities");
    let asking = Settings {
        ask_quality: true,
        ..english()
    };
    let mut h = window(&env, asking);
    type_link(&mut h, &format!("{}/multi/master.m3u8", env.base));
    until(&mut h, "the qualities", |h| {
        h.query_by_label(EN.all_qualities).is_some()
    });
    // The checkbox among the labels that name it (the file preview may too).
    let checked = |h: &Harness<'static, State>, label: &str| {
        h.get_all_by_label_contains(label)
            .filter_map(|n| egui_kittest::kittest::NodeT::accesskit_node(&n).toggled())
            .any(|t| t == egui::accesskit::Toggled::True)
    };
    assert!(!checked(&h, EN.all_qualities), "only the default is ticked");
    h.get_by_label(EN.all_qualities).click();
    settle(&mut h);
    assert!(checked(&h, "1080p") && checked(&h, "360p"));
    let _ = h.get_by_label(&(EN.add_n)(2, reelgene_core::resolver::Items::Episodes));
    assert!(checked(&h, EN.all_qualities));
    h.get_by_label(EN.all_qualities).click();
    settle(&mut h);
    assert!(
        !checked(&h, "1080p") && !checked(&h, "360p"),
        "and none again"
    );
}

#[test]
fn a_video_in_several_qualities_asks_which_and_can_take_two() {
    let env = env("qualities");
    let asking = Settings {
        ask_quality: true,
        ..english()
    };
    let mut h = window(&env, asking);
    type_link(&mut h, &format!("{}/multi/master.m3u8", env.base));
    until(&mut h, "the qualities with their sizes", |h| {
        h.query_by_label_contains("1080p · 5.0 Mbps · about")
            .is_some()
    });
    // The default quality (best) is ticked; take the small one as well.
    h.get_by_label_contains("360p").click();
    settle(&mut h);
    let _ = h.get_by_label_contains("for the 2 chosen");
    h.get_by_label(&(EN.add_n)(2, reelgene_core::resolver::Items::Episodes))
        .click();
    settle(&mut h);
    h.get_by_label(EN.start).click();
    settle(&mut h);
    let mut names = Vec::new();
    for _ in 0..300 {
        let jobs = env.rt.block_on(env.engine.snapshot()).unwrap();
        names = jobs
            .iter()
            .flat_map(|j| &j.episodes)
            .filter_map(|e| match &e.status {
                Status::Done { output } => {
                    let name = output.file_name().unwrap().to_string_lossy().into_owned();
                    Some(format!(
                        "{name} = {}",
                        std::fs::read_to_string(output).unwrap()
                    ))
                }
                _ => None,
            })
            .collect();
        if names.len() == 2 {
            break;
        }
        h.run_steps(2);
        std::thread::sleep(Duration::from_millis(10));
    }
    names.sort();
    assert_eq!(
        names,
        ["multi [1080p].ts = sharp", "multi [360p].ts = soft"],
        "one of each, apart by name, each its own quality"
    );
}

#[test]
fn taking_two_qualities_leaves_the_series_waiting_behind_it() {
    let env = env("qualities-then-series");
    let asking = Settings {
        ask_quality: true,
        ..english()
    };
    let mut h = window(&env, asking);
    type_link(&mut h, &format!("{}/multi/master.m3u8", env.base));
    until(&mut h, "the qualities", |h| {
        h.query_by_label_contains("1080p · 5.0 Mbps · about")
            .is_some()
    });
    // A series read meanwhile waits behind the window that is open.
    h.state_mut()
        .desktop
        .read(Url::parse("https://series.test/show/1").unwrap());
    until(&mut h, "the series waits", |h| {
        h.state().gui.as_ref().is_some_and(|g| g.waiting.len() == 1)
    });
    h.get_by_label_contains("360p").click();
    settle(&mut h);
    h.get_by_label(&(EN.add_n)(2, reelgene_core::resolver::Items::Episodes))
        .click();
    settle(&mut h);
    assert!(
        h.state_mut().gui().dialog.is_some(),
        "each quality added used to close a window, the series' with it"
    );
}

#[test]
fn removing_a_job_asks_first() {
    let env = env("remove");
    let url = Url::parse(&format!("{}/show/ep01/index.m3u8", env.base)).unwrap();
    let found = env.rt.block_on(env.engine.discover(&url, None)).unwrap();
    let job: NewJob = found.into_job(url, env.dir.join("downloads"));
    env.rt.block_on(env.engine.add(job)).unwrap();
    let mut h = window(&env, english());
    until(&mut h, "the job row", |h| {
        h.query_all_by_label("ep01").next().is_some()
    });

    h.get_all_by_label(EN.remove).next().unwrap().click();
    settle(&mut h);
    let _ = h.get_by_label(EN.remove_title);
    // The dialog's button is the last "Remove" on screen.
    h.get_all_by_label(EN.remove).last().unwrap().click();
    until(&mut h, "the empty queue", |h| {
        h.query_by_label(EN.empty_title).is_some()
    });
}

#[test]
fn the_window_speaks_traditional_chinese_when_asked() {
    let env = env("zh");
    let settings = Settings {
        language: Some("zh-TW".into()),
        ..Settings::default()
    };
    // The test context has no system fonts for CJK; the real window loads them.
    let mut h = open_with(
        Harness::builder().allow_missing_glyphs(),
        desktop(&env, settings, false),
    );
    settle(&mut h);
    let _ = h.get_by_label("開始");
    let _ = h.get_by_label("設定");
}

#[test]
fn a_folder_picked_in_the_system_dialog_lands_in_settings() {
    let env = env("browse");
    let mut h = window(&env, english());
    h.get_by_label(EN.settings).click();
    settle(&mut h);
    // What the system dialog sends back once a folder is chosen.
    let picked = env.dir.join("videos");
    let _ = h
        .state_mut()
        .desktop
        .tx
        .send(Msg::Picked(Field::Folder, picked.clone()));
    settle(&mut h);
    h.get_by_label(EN.save).click();
    settle(&mut h);
    assert_eq!(h.state_mut().gui().settings.download_dir, Some(picked));
}

#[test]
fn the_problem_report_is_written_to_the_download_folder() {
    let env = env("report");
    let mut h = window(&env, english());
    h.get_by_label(EN.settings).click();
    settle(&mut h);
    h.get_by_label(EN.report).click();
    settle(&mut h);
    let reports: Vec<_> = std::fs::read_dir(env.dir.join("downloads"))
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("reelgene-report-")
        })
        .collect();
    assert_eq!(reports.len(), 1);
    let text = std::fs::read_to_string(reports[0].path()).unwrap();
    assert!(text.contains("reelgene problem report") && text.contains("== queue (0 jobs)"));
    assert!(
        h.query_by_label_contains("Problem report saved").is_some(),
        "a toast says where"
    );
}

#[test]
fn detected_links_survive_the_window_closing_into_the_tray() {
    let env = env("reopen-links");
    let d = desktop(&env, english(), false);
    let mut h = open(Arc::clone(&d));
    d.links(detect::find_links("https://cdn.example/a.m3u8"));
    settle(&mut h);
    let _ = h.get_by_label("Detected links (1)");
    drop(h); // closed into the tray (Wayland: the window is really gone)

    // The clipboard keeps working with no window open.
    d.links(detect::find_links("https://cdn.example/b.m3u8"));
    let h = open(Arc::clone(&d));
    let _ = h.get_by_label("Detected links (2)");
}

#[test]
fn a_series_waiting_for_the_picker_survives_the_window_closing() {
    let env = env("reopen-pick");
    let d = desktop(&env, english(), false);
    let mut h = open(Arc::clone(&d));
    type_link(&mut h, "https://series.test/show/1");
    until(&mut h, "the picker", |h| {
        h.query_by_label((EN.pick_title)(reelgene_core::resolver::Items::Episodes))
            .is_some()
    });
    drop(h);

    let h = open(Arc::clone(&d));
    let _ = h.get_by_label((EN.pick_title)(reelgene_core::resolver::Items::Episodes));
    let _ = h.get_by_label("Add 5 episodes");
}

#[test]
fn a_single_video_is_queued_even_with_no_window_open() {
    let env = env("headless-add");
    let d = desktop(&env, english(), false);
    d.read(Url::parse(&format!("{}/show/ep01/index.m3u8", env.base)).unwrap());
    for _ in 0..300 {
        if !env.rt.block_on(env.engine.snapshot()).unwrap().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut h = open(Arc::clone(&d));
    until(&mut h, "the queued job", |h| {
        h.query_all_by_label("ep01").next().is_some()
    });
    assert!(
        h.query_by_label_contains("Added: ep01").is_some(),
        "its toast waited for the window"
    );
}

#[test]
fn with_no_window_the_tray_starts_the_queue_and_brings_the_window_back() {
    let env = env("tray");
    let d = desktop(&env, english(), false);
    let tray = d.tray_sender();
    // What the menu follows: with no window, nothing else tells it.
    let mut menu = d.watch_running();
    for (cmd, runs) in [(TrayCmd::Start, true), (TrayCmd::Stop, false)] {
        tray(cmd);
        tray(TrayCmd::Show);
        assert!(d.wait_for_tray(), "Show asks for a window");
        d.rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), menu.wait_for(|on| *on == runs))
                .await
                .unwrap_or_else(|_| panic!("{cmd:?} did not reach the menu"))
                .unwrap();
        });
        assert_eq!(d.running(), runs, "{cmd:?} reached the engine");
    }
    tray(TrayCmd::Quit);
    assert!(!d.wait_for_tray(), "Quit ends the program");
}

/// Up to 1024 events wait for whoever is slow to take them; a switch turned
/// among those lost left the tray and the window saying the opposite.
#[test]
fn a_switch_turned_among_missed_events_is_still_known() {
    let env = env("missed");
    // Of its own: holding the events blocks a thread the engine may need.
    let rt = tokio::runtime::Runtime::new().unwrap();
    let d = desktop_on(&rt, &env, english(), false);
    let mut h = open(Arc::clone(&d));
    let busy = d.hold_events();
    env.engine.send(Command::Start);
    env.engine.send(Command::Hold(true));
    for _ in 0..700 {
        env.engine.send(Command::Stop);
        env.engine.send(Command::Start);
    }
    let now = env.rt.block_on(env.engine.switches()).unwrap();
    assert!(now.running && now.held, "{now:?}");
    drop(busy);

    settle(&mut h);
    assert!(h.state_mut().gui().model.held, "the window knows");
    until(&mut h, "the tray to know", |_| d.held() && d.running());
}

#[test]
fn a_second_reelgene_brings_the_window_back_and_hands_over_links() {
    use reelgene_app::handoff::Valid;
    let env = env("handoff");
    let d = desktop(&env, english(), false);
    let handoff = d.handoff();
    assert!(handoff(Valid::Show).ok);
    assert!(d.wait_for_tray(), "with no window open, Show opens one");

    let url = Url::parse(&format!("{}/show/ep01/index.m3u8", env.base)).unwrap();
    assert!(handoff(Valid::Add(vec![url.into()])).ok);
    let mut h = open(Arc::clone(&d));
    until(&mut h, "the handed link, queued", |h| {
        h.query_all_by_label("ep01").next().is_some()
    });
}

/// Pictures of the window for design work, written to `target/screens/`:
/// `cargo test -p reelgene-gui --features screenshots -- --ignored screens`
#[cfg(feature = "screenshots")]
mod screens {
    use super::*;
    use crate::gui::Grabbed;
    use reelgene_core::engine::{EpisodeId, EpisodeView, JobId, JobView, Progress, Status};
    use reelgene_core::failure::{Failure, FailureKind};

    fn out() -> PathBuf {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/screens");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Stand-in for the system's CJK font, which the real window finds itself.
    fn with_cjk(ctx: &egui::Context) {
        let Ok(bytes) = std::fs::read("/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf")
        else {
            return;
        };
        let mut fonts = crate::gui::theme::fonts();
        fonts
            .font_data
            .insert("cjk".into(), Arc::new(egui::FontData::from_owned(bytes)));
        for family in fonts.families.values_mut() {
            family.push("cjk".into());
        }
        ctx.set_fonts(fonts);
    }

    fn ep(id: i64, title: &str, status: Status) -> EpisodeView {
        EpisodeView {
            id: EpisodeId(id),
            index: id,
            title: title.into(),
            status,
        }
    }

    fn demo(gui: &mut Gui) {
        let jobs = vec![
            JobView {
                note: reelgene_core::store::QualityNote {
                    height: Some(1080),
                    size: Some(63_000_000),
                },
                items: reelgene_core::resolver::Items::Episodes,
                id: JobId(1),
                title: "霸道總裁的契約新娘".into(),
                source: "https://example.com/drama/123".into(),
                source_id: 0,
                out_dir: "/home/me/Downloads/reelgene".into(),
                episodes: vec![
                    ep(
                        1,
                        "第1集 命運的相遇",
                        Status::Done {
                            output: "/x".into(),
                        },
                    ),
                    ep(
                        2,
                        "第2集 契約",
                        Status::Done {
                            output: "/x".into(),
                        },
                    ),
                    ep(3, "第3集 誤會", Status::Downloading),
                    ep(4, "第4集 真相", Status::Downloading),
                    ep(5, "第5集 離別", Status::Queued),
                    ep(
                        6,
                        "第6集 重逢",
                        Status::Failed {
                            error: Failure::new(
                                FailureKind::NotFound,
                                "HTTP 404 from https://cdn.example/seg6.ts",
                            ),
                        },
                    ),
                ],
            },
            JobView {
                note: Default::default(),
                items: reelgene_core::resolver::Items::Episodes,
                id: JobId(2),
                title: "Weekend trip vlog".into(),
                source: "https://example.org/v/trip.m3u8".into(),
                source_id: 0,
                out_dir: "/home/me/Downloads/reelgene".into(),
                episodes: vec![ep(7, "Weekend trip vlog", Status::Paused)],
            },
        ];
        gui.model.load(jobs, -100.0);
        let progress = |ep: i64, done: usize, speed: f64| Progress {
            job: JobId(1),
            episode: EpisodeId(ep),
            bytes: done as u64 * 1_200_000,
            total: None,
            segments: Some((done, 40)),
            speed,
        };
        let rows = &mut gui.model.jobs[0].episodes;
        rows[2].progress = Some(progress(3, 18, 2_400_000.0));
        rows[3].progress = Some(progress(4, 4, 1_100_000.0));
        gui.model.running = true;
    }

    fn picker(
        g: &Gui,
        url: Url,
        found: reelgene_core::engine::Discovery,
        qualities: Vec<reelgene_core::engine::QualityOption>,
    ) -> super::super::dialogs::Pick {
        let read = super::super::dialogs::ToPick {
            url,
            found,
            qualities,
            kept: None,
        };
        super::super::dialogs::Pick::new(read, &g.settings, g.download_dir())
    }

    fn shoot(name: &str, theme: egui::Theme, language: &str, setup: impl FnOnce(&mut Gui)) {
        shoot_sized(name, [900.0, 640.0], theme, language, setup);
    }

    fn shoot_sized(
        name: &str,
        size: [f32; 2],
        theme: egui::Theme,
        language: &str,
        setup: impl FnOnce(&mut Gui),
    ) {
        shoot_then(name, size, theme, language, setup, |_| {});
    }

    /// The playlist window as the series' fifth episode comes: three are in
    /// the folder, one missing, the last added just before.
    fn paste_window(g: &mut Gui) {
        let mut text = String::from(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-KEY:METHOD=AES-128,\
             URI=\"https://cdn.example.com/v/e8c81aa2/crypt.key?auth_key=1-r-0-aa\",\
             IV=0x914cf888a31648d622b38cc70c188e06\n",
        );
        for i in 0..288 {
            text.push_str(&format!(
                "#EXTINF:5.000,\nhttps://cdn.example.com/v/e8c81aa2/e8c81aa2{i}.ts?auth_key=1-r-0-{i}\n"
            ));
        }
        text.push_str("#EXT-X-ENDLIST\n");
        let downloads = g.desktop.places.downloads.clone();
        std::fs::create_dir_all(&downloads).unwrap();
        for ep in ["1", "2", "4"] {
            let name = format!("霸道總裁的契約新娘-{ep}.mp4");
            std::fs::write(downloads.join(name), "x").unwrap();
        }
        let last = super::super::paste::Last {
            title: "霸道總裁的契約新娘".into(),
            episode: "4".into(),
        };
        let mut form = super::super::paste::PasteForm::new(g.t, Some(text), Some(&last));
        form.check = super::super::paste::Check::Passed(reelgene_core::resolver::pasted::Checked {
            pieces: 288,
            secs: 1440.0,
            encrypted: true,
            height: None,
            ends: true,
        });
        g.dialog = Some(super::super::Dialog::Paste(Box::new(form)));
    }

    /// The extension's Download: a video in three qualities from a page
    /// that names its episode, three of the series already there.
    fn download_window(g: &mut Gui) {
        use reelgene_core::engine::{Discovery, QualityOption};
        use reelgene_core::hls::Quality;
        use reelgene_core::resolver::{Discovered, EpisodeRef, ItemKind};
        let downloads = g.desktop.places.downloads.clone();
        std::fs::create_dir_all(&downloads).unwrap();
        for ep in ["1", "2", "4"] {
            std::fs::write(downloads.join(format!("霸道總裁的契約新娘-{ep}.mp4")), "x").unwrap();
        }
        let option = |height: u32, mb: u64| QualityOption {
            quality: Quality::Height(height),
            height,
            bitrate: 0,
            size: Some(mb * 1_000_000),
        };
        let link = super::super::paste::ToName {
            url: Url::parse("https://cdn.example.com/v/e8c81aa2/index.m3u8").unwrap(),
            page_title: Some("《霸道總裁的契約新娘》第5集 - 線上看".into()),
            found: Discovery {
                resolver: "direct".into(),
                found: Discovered {
                    title: "index".into(),
                    spec: json!({}),
                    episodes: vec![EpisodeRef {
                        index: 1,
                        title: "index".into(),
                        hint: json!({}),
                        kind: ItemKind::Video,
                    }],
                },
            },
            qualities: vec![option(1080, 412), option(720, 236), option(480, 118)],
            kept: None,
        };
        let form = super::super::paste::PasteForm::for_link(g.t, link, None, &g.settings);
        g.dialog = Some(super::super::Dialog::Paste(Box::new(form)));
    }

    /// `then` acts on the window before the picture: scrolls, clicks.
    fn shoot_then(
        name: &str,
        size: [f32; 2],
        theme: egui::Theme,
        language: &str,
        setup: impl FnOnce(&mut Gui),
        then: impl FnOnce(&mut Harness<'static, State>),
    ) {
        let env = env(name);
        // The window applies its own theme setting, over the harness's.
        let named = match theme {
            egui::Theme::Light => "light",
            egui::Theme::Dark => "dark",
        };
        let settings = Settings {
            language: Some(language.into()),
            theme: named.into(),
            ..Settings::default()
        };
        let builder = Harness::builder()
            .with_size(size)
            .with_theme(theme)
            .allow_missing_glyphs();
        let mut h = open_with(builder, desktop(&env, settings, false));
        with_cjk(&h.ctx);
        setup(h.state_mut().gui());
        h.run_steps(8);
        then(&mut h);
        h.run_steps(8);
        h.render()
            .expect("render")
            .save(out().join(format!("{name}.png")))
            .unwrap();
    }

    #[test]
    #[ignore = "renders through wgpu; run by hand"]
    fn screens() {
        // Windows smaller than their dialogs: the least one can be, and what
        // a 1366x768 laptop leaves at 150 % scaling.
        for (name, size, language) in [
            ("small-settings", [480.0, 320.0], "zh-TW"),
            ("small-settings-en", [560.0, 440.0], "en"),
            ("laptop-settings-en", [900.0, 440.0], "en"),
        ] {
            shoot_sized(name, size, egui::Theme::Dark, language, |g| {
                let form = g.settings_form();
                g.dialog = Some(super::super::Dialog::Settings(Box::new(form)));
            });
        }
        for (name, size) in [
            ("small-paste", [480.0, 320.0]),
            ("laptop-paste", [900.0, 440.0]),
        ] {
            shoot_sized(name, size, egui::Theme::Dark, "zh-TW", paste_window);
        }

        use egui::Theme::{Dark, Light};
        shoot("empty", Dark, "en", |_| {});
        shoot("queue-dark", Dark, "en", demo);
        shoot("queue-light", Light, "en", demo);
        shoot("queue-zh", Dark, "zh-TW", demo);
        // A page's title, as long as they come.
        let long = |g: &mut Gui| {
            demo(g);
            for job in &mut g.model.jobs {
                job.title = "春天的京都三日散步行程分享，哲學之道、南禪寺與鴨川沿岸的咖啡店，\
                             還有一間藏在巷子裡的甜點店（完整版）4K 高畫質中文字幕"
                    .into();
            }
        };
        shoot("queue-long", Dark, "zh-TW", long);
        shoot_sized("narrow-long", [560.0, 460.0], Light, "en", long);
        shoot("failures", Dark, "zh-TW", |g| {
            demo(g);
            g.toast_failure(&Failure::new(
                FailureKind::NoVideoNoYtDlp,
                "found no video on this page (with yt-dlp installed, reelgene tries pages like \
                 this too)",
            ));
            g.toast_failure(&Failure::new(
                FailureKind::QueueSetAside,
                "the queue was damaged (database disk image is malformed): it was moved to \
                 /home/me/.local/share/reelgene/queue.db.bad, and an empty one started. Videos \
                 already downloaded are not affected",
            ));
        });
        shoot("grabbed", Dark, "zh-TW", |g| {
            demo(g);
            for link in detect::find_links(
                "https://cdn.example.com/show/ep01/index.m3u8 http://192.168.1.20/movie.mp4 \
                 https://cdn.example.com/v/abc/abc2.ts?auth_key=1-2-0-ff",
            ) {
                g.grabbed.push(Grabbed {
                    link,
                    busy: false,
                    from_browser: None,
                });
            }
            g.toast("已加入：霸道總裁的契約新娘".into(), false);
        });
        shoot_sized("settings", [900.0, 820.0], Dark, "zh-TW", |g| {
            let form = g.settings_form();
            g.dialog = Some(super::super::Dialog::Settings(Box::new(form)));
        });
        // Save greyed by an archive an older version saved as ffmpeg.
        shoot_sized("settings-blocked", [900.0, 820.0], Dark, "zh-TW", |g| {
            g.settings.ffmpeg = Some(PathBuf::from("/tools/FFmpeg-n8.1.3.zip"));
            let form = g.settings_form();
            g.dialog = Some(super::super::Dialog::Settings(Box::new(form)));
        });
        shoot("rename", Dark, "zh-TW", |g| {
            demo(g);
            let form = super::super::dialogs::Rename::new(
                EpisodeId(1),
                std::path::Path::new("/downloads/霸道總裁的契約新娘-2.mp4"),
            );
            g.dialog = Some(super::super::Dialog::Rename(Box::new(form)));
        });
        // A page waited for in the browser, and what the extension sent.
        shoot("browser", Dark, "zh-TW", |g| {
            demo(g);
            g.pages.push(super::super::PageWait {
                url: Url::parse("https://video.example.com/watch/42").unwrap(),
                error: "no video found on the page".into(),
                opened: true,
            });
            for (path, secs, aside) in [
                ("v/abc/index.m3u8", 1453.0, false),
                ("ad/pre.m3u8", 15.0, true),
            ] {
                let url = Url::parse(&format!("https://cdn.example.com/{path}?auth_key=1-r-0-aa"))
                    .unwrap();
                g.grabbed.push(Grabbed {
                    link: detect::Link {
                        kind: detect::classify(&url),
                        private: false,
                        url,
                    },
                    busy: false,
                    from_browser: Some(super::super::FromBrowser {
                        title: Some("霸道總裁的契約新娘 第3集".into()),
                        headers: Vec::new(),
                        secs: Some(secs),
                        live: false,
                        aside,
                    }),
                });
            }
        });
        shoot_sized("narrow", [560.0, 460.0], Dark, "zh-TW", demo);
        shoot_sized("narrowest", [480.0, 320.0], Dark, "zh-TW", demo);
        shoot_sized("narrowest-en", [480.0, 320.0], Light, "en", demo);
        for (name, theme, language) in [("paste", Dark, "zh-TW"), ("paste-light", Light, "en")] {
            shoot_sized(name, [900.0, 640.0], theme, language, paste_window);
        }
        for (name, theme, language) in
            [("download", Dark, "zh-TW"), ("download-light", Light, "en")]
        {
            shoot_sized(name, [900.0, 560.0], theme, language, download_window);
        }
        // An episode that is there already, and what to do about it.
        let t = super::super::text::pick(Some("zh-TW"));
        shoot_then(
            "paste-taken",
            [900.0, 720.0],
            Dark,
            "zh-TW",
            paste_window,
            move |h| {
                super::retype(h, t.paste_episode_help, "2");
                h.get_by_label(&(t.paste_taken_replace)("霸道總裁的契約新娘-2.ts"))
                    .click();
                super::settle(h);
            },
        );
        shoot_sized("pick", [900.0, 700.0], Dark, "zh-TW", |g| {
            use reelgene_core::resolver::{Discovered, EpisodeRef, ItemKind};
            let found = Discovered {
                title: "霸道總裁的契約新娘".into(),
                spec: json!({}),
                episodes: (1..=40)
                    .map(|i| EpisodeRef {
                        index: i,
                        title: format!("第{i}集"),
                        hint: json!({}),
                        kind: ItemKind::Video,
                    })
                    .collect(),
            };
            let d = reelgene_core::engine::Discovery {
                resolver: "direct".into(),
                found,
            };
            let url = Url::parse("https://example.com/drama/123").unwrap();
            let qualities = [(1080, 4_200_000), (720, 2_100_000), (480, 900_000)]
                .map(|(height, bitrate)| reelgene_core::engine::QualityOption {
                    quality: reelgene_core::hls::Quality::Height(height),
                    height,
                    bitrate,
                    size: Some(bitrate / 8 * 120),
                })
                .to_vec();
            let pick = picker(g, url, d, qualities);
            g.dialog = Some(super::super::Dialog::Pick(Box::new(pick)));
        });
        shoot_sized("pick-told", [900.0, 700.0], Dark, "zh-TW", |g| {
            use reelgene_core::resolver::{Discovered, EpisodeRef, ItemKind};
            let found = Discovered {
                title: "霸道總裁的契約新娘".into(),
                spec: json!({}),
                episodes: (1..=40)
                    .map(|i| EpisodeRef {
                        index: i,
                        title: format!("第{i}集"),
                        hint: json!({}),
                        kind: ItemKind::Video,
                    })
                    .collect(),
            };
            let d = reelgene_core::engine::Discovery {
                resolver: "direct".into(),
                found,
            };
            let url = Url::parse("https://example.com/drama/123").unwrap();
            // Told, not asked: only the one the settings' quality gets.
            let qualities = [(1080, 4_200_000)]
                .map(|(height, bitrate)| reelgene_core::engine::QualityOption {
                    quality: reelgene_core::hls::Quality::Height(height),
                    height,
                    bitrate,
                    size: Some(bitrate / 8 * 120),
                })
                .to_vec();
            let pick = picker(g, url, d, qualities);
            g.dialog = Some(super::super::Dialog::Pick(Box::new(pick)));
        });
        shoot_sized("pick-post", [900.0, 560.0], Dark, "zh-TW", |g| {
            use reelgene_core::resolver::{Discovered, EpisodeRef, ItemKind};
            let found = Discovered {
                title: "春日京都散步".into(),
                spec: json!({}),
                episodes: (1..=3)
                    .map(|i| EpisodeRef {
                        index: i,
                        title: format!("春日京都散步 #{i}"),
                        hint: json!({}),
                        kind: ItemKind::Picture,
                    })
                    .collect(),
            };
            let d = reelgene_core::engine::Discovery {
                resolver: "direct".into(),
                found,
            };
            let url = Url::parse("https://example.com/post/123").unwrap();
            // Files come in one quality: nothing to choose or tell.
            let pick = picker(g, url, d, Vec::new());
            g.dialog = Some(super::super::Dialog::Pick(Box::new(pick)));
        });
        shoot("settings-light", Light, "en", |g| {
            let form = g.settings_form();
            g.dialog = Some(super::super::Dialog::Settings(Box::new(form)));
        });
        use super::super::dialogs::Tab;
        for (name, theme, lang, tab) in [
            ("settings-connections", Light, "en", Tab::Connections),
            ("settings-connections-zh", Dark, "zh-TW", Tab::Connections),
            ("settings-look", Dark, "zh-TW", Tab::Look),
            ("settings-behaviour", Dark, "en", Tab::Behaviour),
            ("settings-tools", Dark, "zh-TW", Tab::Tools),
            ("settings-tools-light", Light, "en", Tab::Tools),
        ] {
            shoot(name, theme, lang, move |g| {
                let mut form = g.settings_form();
                form.tab = tab;
                g.dialog = Some(super::super::Dialog::Settings(Box::new(form)));
            });
        }
        // The browser page set up for two browsers, and not set up.
        for (name, theme, lang, set_up) in [
            ("settings-browser", Dark, "zh-TW", true),
            ("settings-browser-light", Light, "en", false),
        ] {
            shoot(name, theme, lang, move |g| {
                use reelgene_app::browser::{Registration, Status};
                let on = if set_up {
                    Registration::Here
                } else {
                    Registration::Absent
                };
                g.desktop
                    .set_browser_state(super::super::desktop::BrowserState {
                        status: Some(Ok(Status {
                            extension_dir: "/home/me/.local/share/reelgene/browser-extension"
                                .into(),
                            extension_current: true,
                            browsers: vec![
                                ("Chrome", on.clone()),
                                ("Edge", on),
                                ("Brave", Registration::NoBrowser),
                                ("Vivaldi", Registration::NoBrowser),
                                ("Chromium", Registration::NoBrowser),
                            ],
                        })),
                        busy: false,
                    });
                let mut form = g.settings_form();
                form.tab = Tab::Browser;
                g.dialog = Some(super::super::Dialog::Settings(Box::new(form)));
            });
        }
        // The link field's menu, open.
        shoot_then(
            "input-menu",
            [900.0, 420.0],
            Dark,
            "zh-TW",
            |g| g.input = "https://example.com/show/index.m3u8".into(),
            |h| {
                h.get_by_role(egui::accesskit::Role::TextInput)
                    .click_secondary()
            },
        );
        // The yt-dlp part of the tools page, in both languages.
        for (name, theme, lang) in [
            ("settings-yt-dlp", Dark, "zh-TW"),
            ("settings-yt-dlp-light", Light, "en"),
        ] {
            let t = super::super::text::pick(Some(lang));
            shoot_then(
                name,
                [900.0, 640.0],
                theme,
                lang,
                |g| {
                    let mut form = g.settings_form();
                    form.tab = Tab::Tools;
                    g.dialog = Some(super::super::Dialog::Settings(Box::new(form)));
                },
                move |h| {
                    h.get_by_role_and_label(egui::accesskit::Role::TextInput, t.yt_source)
                        .scroll_to_me();
                },
            );
        }
        // The cookies part of the tools page: imported, the steps open.
        for (name, theme, lang) in [
            ("settings-cookies", Dark, "zh-TW"),
            ("settings-cookies-light", Light, "en"),
        ] {
            let t = super::super::text::pick(Some(lang));
            shoot_then(
                name,
                [900.0, 640.0],
                theme,
                lang,
                |g| {
                    let file = g.desktop.places.data_dir.join("exported.txt");
                    std::fs::write(
                        &file,
                        "# Netscape HTTP Cookie File\n\
                         .site.example\tTRUE\t/\tTRUE\t0\tSID\ta\n\
                         .accounts.site.example\tTRUE\t/\tTRUE\t0\tHSID\tb\n",
                    )
                    .unwrap();
                    let jar = g.desktop.yt_dlp.config().cookies.unwrap();
                    jar.import(&file, reelgene_core::cookies::now()).unwrap();
                    g.desktop.load_cookies();
                    let mut form = g.settings_form();
                    form.tab = Tab::Tools;
                    g.dialog = Some(super::super::Dialog::Settings(Box::new(form)));
                },
                move |h| {
                    h.get_by_label(t.cookies_how).scroll_to_me();
                    h.run_steps(4);
                    h.get_by_label(t.cookies_how).click();
                    h.run_steps(4);
                    h.get_by_label(t.cookies_remove).scroll_to_me();
                },
            );
        }
    }
}

#[test]
fn a_small_window_still_shows_a_dialogs_buttons() {
    let env = env("small-window");
    // The least a window can be, and what a 1366x768 laptop leaves at 150 %.
    for size in [[480.0, 320.0], [560.0, 440.0], [900.0, 440.0]] {
        let mut h = open_with(
            Harness::builder().with_size(size),
            desktop(&env, english(), true),
        );
        let seen = |h: &Harness<'static, State>, label: &str| {
            let rect = h.get_by_label(label).rect();
            assert!(
                egui::Rect::from_min_size(egui::Pos2::ZERO, size.into()).contains_rect(rect),
                "{label} at {rect:?} in {size:?}"
            );
        };
        for tab in super::dialogs::TABS {
            let gui = h.state_mut().gui.as_mut().unwrap();
            let mut form = gui.settings_form();
            form.tab = tab;
            gui.dialog = Some(super::Dialog::Settings(Box::new(form)));
            h.run_steps(5);
            seen(&h, EN.save);
            seen(&h, EN.cancel);
        }
        if size[1] > 400.0 {
            let gui = h.state_mut().gui.as_mut().unwrap();
            let form = super::paste::PasteForm::new(gui.t, None, None);
            gui.dialog = Some(super::Dialog::Paste(Box::new(form)));
            h.run_steps(5);
            seen(&h, EN.paste_add);
        }
    }
}

#[test]
fn a_browser_that_starts_another_copy_is_told_at_start() {
    let env = env("browser-others");
    let mut h = window(&env, english());
    let old = env.dir.join("old").join("reelgene");
    // What the start-up refresh sends when an older copy still answers.
    let _ = h
        .state_mut()
        .desktop
        .tx
        .send(Msg::BrowserOthers(vec![("Chrome", old.clone())]));
    h.state_mut().desktop.wake();
    let said = (EN.browser_other_start)("Chrome", &old.display().to_string());
    until(&mut h, "the other copy is named", |h| {
        h.state()
            .gui
            .as_ref()
            .is_some_and(|g| g.toasts.iter().any(|t| t.text == said && t.error))
    });
    assert!(said.contains("Settings → Browser → Set up again"), "{said}");
}

#[test]
fn a_portable_copy_that_moved_says_to_load_the_extension_again() {
    let env = env("browser-moved");
    let mut h = window(&env, english());
    let dir = env.dir.join("new").join("data").join("browser-extension");
    // What the start-up refresh sends when it pointed the browser here
    // from a place that is gone, the extension's folder carried along.
    let _ = h
        .state_mut()
        .desktop
        .tx
        .send(Msg::BrowserMoved(dir.clone()));
    h.state_mut().desktop.wake();
    let said = (EN.browser_moved)(&dir.display().to_string());
    until(&mut h, "the folder to load again", |h| {
        h.state()
            .gui
            .as_ref()
            .is_some_and(|g| g.toasts.iter().any(|t| t.text == said))
    });
    assert!(
        said.contains("Load unpacked") && said.contains("Settings → Browser"),
        "{said}"
    );
}

#[test]
fn the_extensions_download_opens_a_window_to_name_the_video() {
    use reelgene_app::handoff::{Link, Valid};
    let env = env("download");
    let d = desktop(
        &env,
        Settings {
            quality: "480".into(),
            ..english()
        },
        false,
    );
    let handoff = d.handoff();
    // A video in two qualities, from a page that names its episode.
    let url = Url::parse(&format!("{}/multi/master.m3u8", env.base)).unwrap();
    let link = Link {
        url,
        title: Some("《My Show》第5集".into()),
        headers: vec![("Referer".into(), "https://site.example/watch".into())],
    };
    assert!(handoff(Valid::Download(vec![link])).ok);
    assert!(d.wait_for_tray(), "with no window open, one opens");
    let mut h = open(Arc::clone(&d));
    until(&mut h, "the naming window", |h| {
        h.query_by_label(EN.download_title).is_some()
    });
    assert_eq!(field_value(&h, EN.paste_name), "My Show");
    assert_eq!(field_value(&h, EN.paste_episode_help), "5");
    assert_eq!(field_value(&h, EN.paste_file_help), "My Show-5");
    let _ = h.get_by_label_contains((EN.download_from)("127.0.0.1").as_str());
    assert!(
        h.query_by_label(EN.paste_referer_help).is_none()
            && h.query_by_label(EN.paste_check).is_none(),
        "its page came with it, and it was found playing"
    );
    // The settings' quality comes chosen, and nothing is queued yet.
    let combo = h.get_by_label(EN.download_quality_help);
    let shown = egui_kittest::kittest::NodeT::accesskit_node(&combo)
        .value()
        .unwrap_or_default();
    assert!(shown.starts_with("360p ·"), "{shown}");
    assert!(env.rt.block_on(env.engine.snapshot()).unwrap().is_empty());
    // Another can be chosen.
    combo.click();
    settle(&mut h);
    h.get_by_label_contains("1080p ·").click();
    settle(&mut h);

    h.get_by_label(EN.paste_add).click();
    settle(&mut h);
    assert!(h.query_by_label(EN.download_title).is_none(), "closed");
    let jobs = queued(&env, 1);
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    assert_eq!(jobs[0].title, "My Show-5");
    assert_eq!(jobs[0].episodes[0].title, "My Show-5");
    assert_eq!(jobs[0].note.height, Some(1080), "as chosen");
    assert_eq!(
        jobs[0].out_dir,
        env.dir.join("downloads"),
        "no folder of its own"
    );
    h.get_by_label(EN.start).click();
    until(&mut h, "the download to finish", |h| {
        h.query_by_label_contains(EN.done).is_some()
    });
    assert_eq!(
        std::fs::read(env.dir.join("downloads").join("My Show-5.ts")).unwrap(),
        b"sharp"
    );
}

#[test]
fn a_posts_pictures_open_the_picker_and_become_one_job() {
    use reelgene_app::handoff::{Given, GivenPost, Valid, check_post};
    use reelgene_app::to_name::{self, Keep};
    use reelgene_core::resolver::Items;
    let env = env("post");
    let d = desktop(&env, english(), false);
    let post = |title: &str| GivenPost {
        page: "https://site.example/p/1".into(),
        title: Some(title.into()),
        pictures: (1..=3)
            .map(|n| Given::plain(format!("https://cdn.example/{n}.jpg")))
            .collect(),
    };
    assert!(d.handoff()(Valid::Post(check_post(post("Spring")).unwrap())).ok);
    assert!(d.wait_for_tray(), "with no window open, one opens");
    let mut h = open(Arc::clone(&d));
    let title = (EN.pick_title)(Items::Pictures);
    until(&mut h, "the picker", |h| h.query_by_label(title).is_some());
    assert!(env.rt.block_on(env.engine.snapshot()).unwrap().is_empty());
    h.get_by_label_contains("Spring #2").click();
    settle(&mut h);
    h.get_by_label(&(EN.add_n)(2, Items::Pictures)).click();
    settle(&mut h);
    let jobs = queued(&env, 1);
    let titles: Vec<&str> = jobs[0].episodes.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(titles, ["Spring #1", "Spring #3"]);
    assert_eq!(jobs[0].items, Items::Pictures);

    // One sent while reelgene was closed opens the same, and is kept until
    // it is added or cancelled: reelgene may be quit before.
    to_name::keep(&env.dir, &[Keep::Post(post("Autumn"))]).unwrap();
    d.read_kept();
    until(&mut h, "the second picker", |h| {
        h.query_by_label_contains("Autumn #3").is_some()
    });
    settle(&mut h);
    assert_eq!(to_name::waiting(&env.dir).len(), 1, "kept until picked");
    h.get_by_label(EN.cancel).click();
    settle(&mut h);
    assert!(h.query_by_label(title).is_none(), "closed");
    assert!(to_name::waiting(&env.dir).is_empty());
}

/// Sent while reelgene was closed (the native host kept it and started
/// reelgene): the window opens on it as on one sent now, the file goes once
/// that window closes, and reading the folder again opens no second one.
#[test]
fn a_video_sent_while_closed_opens_its_naming_window_when_reelgene_starts() {
    use reelgene_app::handoff::{Given, Valid};
    use reelgene_app::to_name;
    let env = env("kept");
    let d = desktop(&env, english(), false);
    let url = format!("{}/multi/master.m3u8", env.base);
    let sent = |title: &str| Given {
        url: url.clone(),
        title: Some(title.into()),
        headers: vec![("Referer".into(), "https://site.example/watch".into())],
    };
    to_name::keep(
        &env.dir,
        &[
            to_name::Keep::Link(sent("《My Show》第7集")),
            to_name::Keep::Link(sent("《My Show》第8集")),
        ],
    )
    .unwrap();
    d.read_kept();
    let mut h = open(Arc::clone(&d));
    until(&mut h, "the naming window", |h| {
        h.query_by_label(EN.download_title).is_some()
    });
    assert_eq!(field_value(&h, EN.paste_episode_help), "7");
    // Asked to come forward again (a reelgene started for a later link):
    // nothing read twice.
    assert!(d.handoff()(Valid::Show).ok);
    settle(&mut h);
    assert_eq!(to_name::waiting(&env.dir).len(), 2, "kept until named");

    h.get_by_label(EN.paste_add).click();
    settle(&mut h);
    until(&mut h, "the second naming window", |h| {
        h.query_by_label(EN.download_title).is_some()
    });
    assert_eq!(field_value(&h, EN.paste_episode_help), "8");
    assert_eq!(to_name::waiting(&env.dir).len(), 1);
    h.get_by_label(EN.cancel).click();
    settle(&mut h);
    assert!(h.query_by_label(EN.download_title).is_none(), "no third");
    assert!(to_name::waiting(&env.dir).is_empty());
    let jobs = queued(&env, 1);
    assert_eq!(jobs.len(), 1, "{jobs:?}");
    assert_eq!(jobs[0].title, "My Show-7");
}

/// The extension's "read this page": the page's address alone, named and
/// offered as the video reelgene finds there.
#[test]
fn a_page_the_extension_hands_over_is_read_and_named() {
    use reelgene_app::handoff::{self, Valid};
    let env = env("download-page");
    let html = format!(
        "<html><head><title>My Show - Episode 5</title></head>\
         <body><video src=\"{}/multi/master.m3u8\"></video></body></html>",
        env.base
    );
    let base = serve(HashMap::from([
        ("/watch/42", html.into_bytes()),
        (
            "/watch/43",
            b"<html><body>a player built by scripts</body></html>".to_vec(),
        ),
    ]));
    let d = desktop(&env, english(), false);
    let handoff = d.handoff();
    let send = |path: &str| {
        let line = serde_json::json!({
            "v": 1, "cmd": "download", "links": [{ "url": format!("{base}{path}") }],
        });
        let asked = handoff::parse(line.to_string().as_bytes()).unwrap();
        assert!(matches!(asked, Valid::Download(_)), "{asked:?}");
        assert!(handoff(asked).ok);
    };
    send("/watch/42");
    assert!(d.wait_for_tray(), "with no window open, one opens");
    let mut h = open(Arc::clone(&d));
    until(&mut h, "the naming window", |h| {
        h.query_by_label(EN.download_title).is_some()
    });
    assert_eq!(field_value(&h, EN.paste_name), "My Show");
    assert_eq!(field_value(&h, EN.paste_episode_help), "5");
    let _ = h.get_by_label(EN.download_quality_help);
    assert!(env.rt.block_on(env.engine.snapshot()).unwrap().is_empty());
    h.get_by_label(EN.paste_add).click();
    settle(&mut h);
    assert_eq!(queued(&env, 1)[0].title, "My Show-5");

    // Nothing there: listed as a pasted page is, never just gone.
    send("/watch/43");
    until(&mut h, "the page to be found wanting", |h| {
        h.query_by_label(EN.needs_extension).is_some()
    });
    assert_eq!(queued(&env, 1).len(), 1, "nothing else queued");
}

/// As the naming window does for one video, the picker offers every quality
/// of a series handed over, whatever the settings say about asking.
#[test]
fn a_series_handed_over_to_choose_from_offers_its_qualities() {
    use reelgene_app::handoff::Valid;
    let env = env_of("download-series", "/multi/master.m3u8");
    let d = desktop(&env, english(), false);
    let series = Url::parse(&format!("{}/series", env.base)).unwrap();
    assert!(d.handoff()(Valid::Download(vec![series.clone().into()])).ok);
    let mut h = open(Arc::clone(&d));
    until(&mut h, "the qualities beside the episodes", |h| {
        h.query_by_label(EN.all_qualities).is_some()
            && h.query_by_label_contains("Episode 5").is_some()
    });
    drop(h);
    // One read as a pasted link is told its quality, not asked.
    let mut h = window(&env, english());
    type_link(&mut h, series.as_str());
    until(&mut h, "the episodes", |h| {
        h.query_by_label_contains("Episode 5").is_some()
    });
    assert!(h.query_by_label(EN.all_qualities).is_none());
}

#[test]
fn a_page_title_without_an_episode_goes_on_with_the_last_video() {
    use super::paste::{Last, PasteForm, ToName};
    let found = |title: &str| ToName {
        url: Url::parse("https://cdn.example/v/index.m3u8").unwrap(),
        page_title: Some(title.into()),
        found: reelgene_core::engine::Discovery {
            resolver: "direct".into(),
            found: reelgene_core::resolver::Discovered {
                title: "index".into(),
                spec: serde_json::json!({}),
                episodes: Vec::new(),
            },
        },
        qualities: Vec::new(),
        kept: None,
    };
    let last = Last {
        title: "My Show".into(),
        episode: "4".into(),
    };
    let settings = Settings {
        paste_episodes: reelgene_app::settings::EPISODES_FROM_PREVIOUS.into(),
        ..english()
    };
    let env = env("download-last");
    let mut form = PasteForm::for_link(&EN, found("My Show | watch free"), Some(&last), &settings);
    form.refresh(&settings, &places(&env), &[]);
    assert_eq!(form.title, "My Show", "the series goes on");
    assert_eq!(form.episode, "5", "counted on from the last one");
    // Another page: its title as it stands, to be shortened by hand.
    let form = PasteForm::for_link(&EN, found("Another Film"), Some(&last), &settings);
    assert_eq!(form.title, "Another Film");
}
