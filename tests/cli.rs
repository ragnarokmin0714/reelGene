//! The real binary, end to end, against a tiny local server.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Serves fixed bodies, one connection per request, until the test ends.
/// Paths under `/slow/` answer after two seconds; paths under `/referer/`
/// only to a request with a Referer, as a CDN guarding against hotlinks does.
fn serve(routes: HashMap<&'static str, Vec<u8>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let routes = std::sync::Arc::new(routes);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let routes = std::sync::Arc::clone(&routes);
            std::thread::spawn(move || answer(stream, &routes));
        }
    });
    base
}

fn answer(mut stream: std::net::TcpStream, routes: &HashMap<&'static str, Vec<u8>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut first = String::new();
    if reader.read_line(&mut first).is_err() {
        return;
    }
    let mut line = String::new();
    let mut referer = false;
    while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
        referer |= line
            .to_ascii_lowercase()
            .starts_with("referer: https://site.example/");
        line.clear();
    }
    let path = first.split_whitespace().nth(1).unwrap_or("/");
    let path = path.split('?').next().unwrap_or(path);
    if path.starts_with("/slow/") {
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    let hotlinked = path.starts_with("/referer/") && !referer;
    let _ = match routes.get(path).filter(|_| !hotlinked) {
        Some(body) => stream
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .as_bytes(),
            )
            .and_then(|_| stream.write_all(body)),
        None => {
            stream.write_all(b"HTTP/1.1 404 X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        }
    };
}

struct Home(PathBuf);

impl Home {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("reelgene-cli-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn command(&self, args: &[&str]) -> Command {
        self.program(Path::new(env!("CARGO_BIN_EXE_reelgene")), args)
    }

    /// `program` instead of the one built for the tests: a released copy.
    fn program(&self, program: &Path, args: &[&str]) -> Command {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .env("REELGENE_HOME", &self.0)
            // No ffmpeg from the machine running the tests: the output is .ts.
            .env("PATH", "")
            // The native host keeps links for the window but opens none.
            .env("REELGENE_NO_START", "1");
        cmd
    }

    /// Until another process holds this folder's lock.
    fn wait_until_taken(&self) {
        for _ in 0..200 {
            let lock = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(self.0.join("reelgene.lock"))
                .unwrap();
            if lock.try_lock().is_err() {
                return;
            }
            drop(lock);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("nobody took the lock");
    }

    fn path(&self) -> &Path {
        &self.0
    }

    /// Every log file's lines, oldest first.
    fn log(&self) -> String {
        let mut files: Vec<PathBuf> = std::fs::read_dir(self.0.join("logs"))
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default();
        files.sort();
        files
            .iter()
            .filter_map(|f| std::fs::read_to_string(f).ok())
            .collect()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn playlist() -> Vec<u8> {
    b"#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nseg000.ts\n#EXTINF:4.0,\nseg001.ts\n#EXT-X-ENDLIST\n".to_vec()
}

#[test]
fn get_downloads_a_playlist_and_list_shows_it_done() {
    let base = serve(HashMap::from([
        ("/show/ep01/index.m3u8", playlist()),
        ("/show/ep01/seg000.ts", b"first-".to_vec()),
        ("/show/ep01/seg001.ts", b"second".to_vec()),
    ]));
    let home = Home::new("get");
    let url = format!("{base}/show/ep01/index.m3u8");

    let out = home.run(&["get", &url, "--title", "Demo"]);
    assert!(out.status.success(), "{}", text(&out));
    // One video, named by --title, straight in the download folder.
    let file = home.path().join("downloads").join("Demo.ts");
    assert_eq!(
        std::fs::read(&file).unwrap(),
        b"first-second",
        "{}",
        text(&out)
    );
    assert!(
        text(&out).contains("finished: 1 done, 0 failed"),
        "{}",
        text(&out)
    );
    assert!(
        home.path().join("settings.json").exists(),
        "first run writes the defaults"
    );

    let out = home.run(&["list"]);
    assert!(text(&out).contains("[1] Demo  1/1 done"), "{}", text(&out));

    let out = home.run(&["run"]);
    assert!(text(&out).contains("nothing to download"), "{}", text(&out));
}

#[test]
fn a_picture_link_is_saved_as_a_picture() {
    let jpeg = b"\xFF\xD8\xFF\xE0\0\x10JFIF\0\x01picture".to_vec();
    let base = serve(HashMap::from([("/p/cat.jpg", jpeg.clone())]));
    let home = Home::new("picture");
    let out = home.run(&["get", &format!("{base}/p/cat.jpg")]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("1 of 1 picture "), "{}", text(&out));
    let file = home.path().join("downloads").join("cat.jpg");
    assert_eq!(std::fs::read(&file).unwrap(), jpeg, "{}", text(&out));
}

#[test]
fn a_failed_episode_exits_non_zero_and_resume_retries_it() {
    let base = serve(HashMap::from([("/a/index.m3u8", playlist())]));
    let home = Home::new("fail");
    let out = home.run(&["get", &format!("{base}/a/index.m3u8")]);
    assert!(!out.status.success());
    assert!(text(&out).contains("404"), "{}", text(&out));

    let out = home.run(&["list"]);
    assert!(text(&out).contains("1 failed"), "{}", text(&out));
    let out = home.run(&["resume"]);
    assert!(
        !text(&out).contains("1 failed"),
        "queued again: {}",
        text(&out)
    );
}

#[test]
fn a_damaged_queue_is_set_aside_and_reelgene_still_starts() {
    let home = Home::new("damaged");
    let queue = home.path().join("queue.db");
    std::fs::write(&queue, "no database, but long enough to look like a file").unwrap();
    let out = home.run(&["list"]);
    let said = text(&out);
    assert!(out.status.success(), "{said}");
    assert!(
        said.contains("queue.db.bad") && said.contains("not affected"),
        "it says where the queue went: {said}"
    );
    assert!(home.path().join("queue.db.bad").exists());
    let again = text(&home.run(&["list"]));
    assert!(!again.contains("damaged"), "once is enough: {again}");
}

#[test]
fn a_second_instance_is_refused_while_the_first_holds_the_folder() {
    let home = Home::new("lock");
    let lock: File = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(home.path().join("reelgene.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let out = home.run(&["list"]);
    assert!(!out.status.success());
    assert!(text(&out).contains("already running"), "{}", text(&out));

    // doctor takes no lock: it answers while the window is open.
    let out = home.run(&["doctor"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("resolvers  direct"), "{}", text(&out));
}

/// They began with `\\?\` on Windows up to 0.1.0-rc.29: Explorer opens no
/// such path, and one never equals the same folder as a person writes it, so
/// a tools folder among the downloads passed as being elsewhere.
#[test]
fn a_portable_copy_names_its_folders_plainly() {
    let home = Home::new("portable");
    let built = Path::new(env!("CARGO_BIN_EXE_reelgene"));
    let exe = home.path().join(built.file_name().unwrap());
    // A link first: on Linux a program just written may be "busy".
    std::fs::hard_link(built, &exe)
        .or_else(|_| std::fs::copy(built, &exe).map(drop))
        .unwrap();
    std::fs::write(home.path().join("reelgene.portable"), "").unwrap();
    let mut cmd = home.program(&exe, &["doctor"]);
    cmd.env_remove("REELGENE_HOME");
    let said = text(&cmd.output().unwrap());
    assert!(said.contains("mode       portable"), "{said}");
    assert!(!said.contains(r"\\?\"), "{said}");
}

#[test]
fn bad_input_is_explained() {
    let home = Home::new("bad");
    let out = home.run(&["get", "not a url"]);
    assert!(!out.status.success());
    assert!(text(&out).contains("not a link"), "{}", text(&out));
    let out = home.run(&["get", "https://example.com/page", "-e", "x"]);
    assert!(text(&out).contains("--episodes"), "{}", text(&out));
    let out = home.run(&["rm", "42"]);
    assert!(text(&out).contains("no job [42]"), "{}", text(&out));
}

#[test]
fn links_go_to_the_reelgene_already_running() {
    use reelgene_app::handoff::{self, Handler, Reply, Valid};
    use std::sync::{Arc, Mutex};
    let home = Home::new("handoff");
    let rt = tokio::runtime::Runtime::new().unwrap();
    // This test plays the running window: it holds the lock and listens.
    let _instance = reelgene_app::instance::Instance::acquire(home.path()).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let handler: Handler = Arc::new(move |request| {
        log.lock().unwrap().push(request);
        Reply::ok()
    });
    let endpoint = handoff::endpoint(home.path()).unwrap();
    handoff::serve(rt.handle(), &endpoint, handler).unwrap();

    let out = home.run(&["add", "https://cdn.example/a.m3u8"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("handed 1 link"), "{}", text(&out));
    let url = url::Url::parse("https://cdn.example/a.m3u8").unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![Valid::Add(vec![url.into()])]);

    // A title and headers travel with the links.
    let out = home.run(&[
        "add",
        "https://cdn.example/c.m3u8",
        "--title",
        "Named",
        "-H",
        "Referer: https://site.example/",
    ]);
    assert!(out.status.success(), "{}", text(&out));
    match &seen.lock().unwrap()[1] {
        Valid::Add(links) => {
            assert_eq!(links[0].title.as_deref(), Some("Named"));
            assert_eq!(links[0].headers[0].1, "https://site.example/");
        }
        other => panic!("{other:?}"),
    }
    seen.lock().unwrap().pop();

    // Options would be silently lost on the way: refused instead.
    let out = home.run(&["get", "--out", "/elsewhere", "https://cdn.example/b.m3u8"]);
    assert!(!out.status.success());
    assert!(
        text(&out).contains("not the other options"),
        "{}",
        text(&out)
    );
    let out = home.run(&["list"]);
    assert!(text(&out).contains("already running"), "{}", text(&out));
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn a_running_queue_takes_links_handed_to_it() {
    let base = serve(HashMap::from([
        ("/slow/index.m3u8", playlist()),
        ("/slow/seg000.ts", b"slow-".to_vec()),
        ("/slow/seg001.ts", b"later".to_vec()),
        ("/b/index.m3u8", playlist()),
        ("/b/seg000.ts", b"quick-".to_vec()),
        ("/b/seg001.ts", b"one".to_vec()),
    ]));
    let home = Home::new("handed");
    let first = home
        .command(&["get", &format!("{base}/slow/index.m3u8"), "--title", "Slow"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    home.wait_until_taken();
    let out = home.run(&["add", &format!("{base}/b/index.m3u8")]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("handed 1 link"), "{}", text(&out));

    // The first one stays until the handed link is downloaded too.
    let out = first.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
    // Its number depends on which was queued first: the first one looks up
    // its quality before it queues.
    assert!(
        text(&out).contains("handed   queued [") && text(&out).contains("] b"),
        "{}",
        text(&out)
    );
    assert!(
        text(&out).contains("finished: 2 done, 0 failed"),
        "{}",
        text(&out)
    );
    let saved = std::fs::read_dir(home.path().join("downloads"))
        .unwrap()
        .count();
    assert_eq!(saved, 2, "{}", text(&out));
}

#[cfg(unix)]
#[test]
fn a_page_without_a_resolver_is_read_by_the_users_yt_dlp() {
    use std::os::unix::fs::PermissionsExt;
    let base = serve(HashMap::from([(
        "/v/clip.mp4",
        b"moving-pictures".to_vec(),
    )]));
    let home = Home::new("ytdlp");
    let tool = home.path().join("yt-dlp");
    std::fs::write(
        &tool,
        format!(
            "#!/bin/sh\ncase \"$*\" in\n  *--flat-playlist*) echo '{{\"title\":\"Clip\"}}' ;;\n  *) echo '{{\"protocol\":\"http\",\"url\":\"{base}/v/clip.mp4\"}}' ;;\nesac\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    // A stand-in is no official build: allowed, so no release is asked.
    std::fs::write(
        home.path().join("settings.json"),
        format!(
            "{{\"yt_dlp\": \"{}\", \"yt_dlp_unofficial\": true}}",
            tool.display()
        ),
    )
    .unwrap();

    let out = home.run(&["get", &format!("{base}/watch?v=1")]);
    assert!(out.status.success(), "{}", text(&out));
    let file = home.path().join("downloads").join("Clip.mp4");
    assert_eq!(
        std::fs::read(&file).unwrap(),
        b"moving-pictures",
        "{}",
        text(&out)
    );

    let out = home.run(&["doctor"]);
    assert!(text(&out).contains("yt-dlp     /"), "{}", text(&out));
    assert!(
        text(&out).contains("unofficial builds are allowed"),
        "{}",
        text(&out)
    );
    assert!(
        text(&out).contains("yt-dlp key AC0C BBE6 848D 6A87 3464  AF4E 57CF 6593 3B5A 7581"),
        "{}",
        text(&out)
    );
}

#[test]
fn cookies_are_imported_shown_and_removed() {
    let home = Home::new("cookies");
    let exported = home.path().join("exported.txt");
    std::fs::write(
        &exported,
        "# Netscape HTTP Cookie File\n.site.example\tTRUE\t/\tTRUE\t0\tSID\tsecret\n",
    )
    .unwrap();

    let out = home.run(&["cookies"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("none imported"), "{}", text(&out));

    let out = home.run(&["cookies", "import", exported.to_str().unwrap()]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("1 cookies for site.example"),
        "{}",
        text(&out)
    );
    assert!(
        text(&out).contains("delete"),
        "says to delete the export: {}",
        text(&out)
    );
    let shown = text(&home.run(&["doctor"]));
    assert!(
        shown.contains("1 cookies for site.example (imported "),
        "{shown}"
    );
    assert!(!shown.contains("secret"), "{shown}");

    let out = home.run(&["cookies", "import", home.path().to_str().unwrap()]);
    assert!(!out.status.success(), "a folder is no cookies.txt");
    std::fs::write(&exported, "[{\"name\": \"SID\"}]").unwrap();
    let out = home.run(&["cookies", "import", exported.to_str().unwrap()]);
    assert!(!out.status.success());
    assert!(text(&out).contains("JSON"), "{}", text(&out));
    assert!(
        text(&home.run(&["cookies"])).contains("1 cookies"),
        "a refused import keeps the ones before"
    );

    let out = home.run(&["cookies", "remove"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&home.run(&["cookies"])).contains("none imported"));
}

#[cfg(unix)]
#[test]
fn ffmpeg_is_imported_from_a_file_and_used() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new("ffmpeg-from");
    let program = home.path().join("downloaded-ffmpeg");
    std::fs::write(&program, "#!/bin/sh\necho 'ffmpeg version 9.0'\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = home.run(&["ffmpeg", "--from", program.to_str().unwrap()]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("ffmpeg 9.0 in use"), "{}", text(&out));
    assert!(home.path().join("tools/ffmpeg").exists());

    let out = home.run(&["ffmpeg", "--from", "/no/such/ffmpeg.zip"]);
    assert!(!out.status.success());
    let out = home.run(&["ffmpeg", "--from", "x.7z"]);
    assert!(text(&out).contains(".zip and .tar.xz"), "{}", text(&out));
}

#[test]
fn adding_says_which_quality_it_gets_and_how_big() {
    let base = serve(HashMap::from([
        (
            "/multi/master.m3u8",
            b"#EXTM3U\n\
              #EXT-X-STREAM-INF:BANDWIDTH=8000000,RESOLUTION=1920x1080\nv1080.m3u8\n\
              #EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360\nv360.m3u8\n"
                .to_vec(),
        ),
        ("/multi/v1080.m3u8", playlist()),
        ("/multi/v360.m3u8", playlist()),
    ]));
    let home = Home::new("told");
    let url = format!("{base}/multi/master.m3u8");
    let out = home.run(&["add", &url, "--title", "Multi"]);
    assert!(out.status.success(), "{}", text(&out));
    // 8 Mbit/s for the playlist's 8 seconds: 8 MB.
    assert!(
        text(&out).contains("(1080p, about 8.0 MB)"),
        "{}",
        text(&out)
    );
    let out = home.run(&["add", &url, "--title", "Small", "--quality", "480"]);
    assert!(text(&out).contains("(360p, about"), "{}", text(&out));
    let out = home.run(&["list"]);
    assert!(
        text(&out).contains("[1] Multi  0/1 done, 1080p, about 8.0 MB"),
        "{}",
        text(&out)
    );
}

/// Three qualities, the settings' own (the best) first.
fn three_qualities() -> String {
    let piece = |name: &str| {
        format!("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\n{name}.ts\n#EXT-X-ENDLIST\n")
    };
    let base = serve(HashMap::from([
        (
            "/multi/master.m3u8",
            b"#EXTM3U\n\
              #EXT-X-STREAM-INF:BANDWIDTH=8000000,RESOLUTION=1920x1080\nv1080.m3u8\n\
              #EXT-X-STREAM-INF:BANDWIDTH=3000000,RESOLUTION=1280x720\nv720.m3u8\n\
              #EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360\nv360.m3u8\n"
                .to_vec(),
        ),
        ("/multi/v1080.m3u8", piece("a").into_bytes()),
        ("/multi/v720.m3u8", piece("b").into_bytes()),
        ("/multi/v360.m3u8", piece("c").into_bytes()),
        ("/multi/a.ts", b"1080".to_vec()),
        ("/multi/b.ts", b"720".to_vec()),
        ("/multi/c.ts", b"360".to_vec()),
    ]));
    format!("{base}/multi/master.m3u8")
}

/// Runs it with `typed` on its input, as someone answering does.
fn answering(home: &Home, args: &[&str], typed: &str) -> Output {
    let mut child = home
        .command(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Dropped with the block: the end of what is typed.
    let _ = child.stdin.take().unwrap().write_all(typed.as_bytes());
    child.wait_with_output().unwrap()
}

#[test]
fn a_link_alone_is_downloaded() {
    let url = three_qualities();
    let home = Home::new("bare");
    // Nobody at a terminal to answer: as the settings say, and no waiting.
    let out = home.run(&[&url]);
    assert!(out.status.success(), "{}", text(&out));
    let downloads = home.path().join("downloads");
    assert_eq!(std::fs::read(downloads.join("multi.ts")).unwrap(), b"1080");
    // With `get`'s options, before the link or after.
    for args in [
        ["--quality", "720", &url, "--title", "After"],
        [&url, "--quality", "720", "--title", "Before"],
    ] {
        let out = home.run(&args);
        assert!(out.status.success(), "{}", text(&out));
        let name = format!("{}.ts", args[4]);
        assert_eq!(std::fs::read(downloads.join(name)).unwrap(), b"720");
    }
    // A mistyped command is not a link's option.
    let out = home.run(&["gte", &url]);
    assert!(
        text(&out).contains("unrecognized subcommand"),
        "{}",
        text(&out)
    );
}

#[test]
fn asked_which_qualities_two_can_be_taken() {
    let url = three_qualities();
    let home = Home::new("ask");
    std::fs::write(
        home.path().join("settings.json"),
        r#"{"version":2,"language":"zh-TW"}"#,
    )
    .unwrap();
    let out = answering(&home, &["get", "--ask", &url], "7\n3,1\n");
    let said = text(&out);
    assert!(out.status.success(), "{said}");
    assert!(
        said.contains("有 3 種畫質：\n  1) 1080p 約 4.0 MB（預設）\n  2) 720p "),
        "{said}"
    );
    assert!(said.contains("清單裡沒有「7」。"), "{said}");
    assert!(said.contains("finished: 2 done, 0 failed"), "{said}");
    let downloads = home.path().join("downloads");
    let read = |name: &str| std::fs::read(downloads.join(name)).unwrap();
    assert_eq!(read("multi [1080p].ts"), b"1080");
    assert_eq!(read("multi [360p].ts"), b"360");
    // `--quality` says it already.
    let out = answering(&home, &["get", "--ask", &url, "--quality", "720"], "");
    assert!(!out.status.success(), "{}", text(&out));
}

#[test]
fn a_link_skipped_starts_nothing() {
    let url = three_qualities();
    let home = Home::new("ask-skip");
    assert!(
        home.run(&["add", &url, "--title", "Waiting"])
            .status
            .success()
    );
    // `q`, and a terminal closed at the question.
    for typed in ["q\n", ""] {
        let out = answering(&home, &["get", "--ask", &url], typed);
        assert!(out.status.success(), "{}", text(&out));
        assert!(!text(&out).contains("finished"), "{}", text(&out));
    }
    let out = home.run(&["list"]);
    assert!(
        text(&out).contains("[1] Waiting  0/1 done"),
        "{}",
        text(&out)
    );
    assert!(!text(&out).contains("[2]"), "{}", text(&out));
}

#[test]
fn an_open_window_is_left_to_ask() {
    use reelgene_app::handoff::{self, Handler, NOT_A_REQUEST, Reply, Valid};
    use std::sync::{Arc, Mutex};
    let home = Home::new("ask-window");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _instance = reelgene_app::instance::Instance::acquire(home.path()).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let handler: Handler = Arc::new(move |request| {
        let mut log = log.lock().unwrap();
        // The second time, one too old to know the request.
        let old = !log.is_empty() && matches!(request, Valid::Download(_));
        log.push(request);
        if old {
            Reply::refused(NOT_A_REQUEST)
        } else {
            Reply::ok()
        }
    });
    handoff::serve(
        rt.handle(),
        &handoff::endpoint(home.path()).unwrap(),
        handler,
    )
    .unwrap();
    let link = || {
        vec![
            url::Url::parse("https://cdn.example/a.m3u8")
                .unwrap()
                .into(),
        ]
    };
    let out = home.run(&["get", "--ask", "https://cdn.example/a.m3u8"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(*seen.lock().unwrap(), [Valid::Download(link())]);
    let out = home.run(&["get", "--ask", "https://cdn.example/a.m3u8"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(seen.lock().unwrap()[2], Valid::Add(link()));
}

/// Talks to the program as a browser does: a 32-bit length, then JSON.
fn as_browser(
    home: &Home,
    origin: &str,
    messages: &[serde_json::Value],
) -> (Output, Vec<serde_json::Value>) {
    let program = Path::new(env!("CARGO_BIN_EXE_reelgene"));
    as_chrome_starts(home, program, origin, messages)
}

/// As Chrome starts the host its manifest names. On Windows that is
/// through cmd.exe, as Chrome and Edge do unless the
/// NativeHostsExecutablesLaunchDirectly policy is set: `%COMSPEC% /d /c`,
/// the manifest's path (quoted only with a space, as Chrome's command line
/// does), the origin and the window to put a dialog over, in the program's
/// folder. cmd.exe cannot start the verbatim `\\?\` path older versions
/// wrote there, and the browser said only "Error when communicating with the
/// native messaging host". Other systems start it directly with the origin.
fn as_chrome_starts(
    home: &Home,
    program: &Path,
    origin: &str,
    messages: &[serde_json::Value],
) -> (Output, Vec<serde_json::Value>) {
    #[cfg(windows)]
    {
        use reelgene_app::browser::{Family, manifest, program_path};
        use std::os::windows::process::CommandExt;
        let written = manifest(&program_path(program).unwrap(), Family::Chromium);
        let json: serde_json::Value = serde_json::from_str(&written).unwrap();
        let path = PathBuf::from(json["path"].as_str().unwrap());
        let shown = path.display().to_string();
        let quoted = if shown.contains(' ') {
            format!("\"{shown}\"")
        } else {
            shown
        };
        let comspec = std::env::var_os("COMSPEC").map_or_else(
            || PathBuf::from(r"C:\Windows\System32\cmd.exe"),
            PathBuf::from,
        );
        let mut cmd = home.program(&comspec, &[]);
        cmd.raw_arg(format!("/d /c {quoted} {origin} --parent-window=0"))
            .current_dir(path.parent().unwrap());
        run_host(cmd, messages)
    }
    #[cfg(not(windows))]
    run_host(home.program(program, &[origin]), messages)
}

/// As a browser starts the host without cmd.exe: Firefox, and Chrome or
/// Edge under the policy.
fn as_started_directly(
    home: &Home,
    program: &Path,
    origin: &str,
    messages: &[serde_json::Value],
) -> (Output, Vec<serde_json::Value>) {
    let args: &[&str] = if cfg!(windows) {
        &[origin, "--parent-window=0"]
    } else {
        &[origin]
    };
    run_host(home.program(program, args), messages)
}

/// The program started as a browser starts a host: `args` after its name.
fn as_started_by(
    home: &Home,
    args: &[&str],
    messages: &[serde_json::Value],
) -> (Output, Vec<serde_json::Value>) {
    run_host(home.command(args), messages)
}

/// Writes `messages`, closes the pipe as a browser does when it is done,
/// and waits a minute at most: a host that opened a window instead of
/// answering would wait for ever.
fn run_host(mut cmd: Command, messages: &[serde_json::Value]) -> (Output, Vec<serde_json::Value>) {
    use std::io::Read;
    use std::time::{Duration, Instant};
    let mut input = Vec::new();
    for m in messages {
        let body = serde_json::to_vec(m).unwrap();
        input.extend((body.len() as u32).to_ne_bytes());
        input.extend(body);
    }
    let mut child = cmd
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&input).unwrap();
    let drain = |mut pipe: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            bytes
        })
    };
    let stdout = drain(Box::new(child.stdout.take().unwrap()));
    let stderr = drain(Box::new(child.stderr.take().unwrap()));
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("the host did not exit within a minute of its input closing");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let out = Output {
        status,
        stdout: stdout.join().unwrap(),
        stderr: stderr.join().unwrap(),
    };
    let mut answers = Vec::new();
    let mut rest = out.stdout.as_slice();
    while !rest.is_empty() {
        let mut len = [0u8; 4];
        rest.read_exact(&mut len).unwrap();
        let mut body = vec![0; u32::from_ne_bytes(len) as usize];
        rest.read_exact(&mut body).unwrap();
        answers.push(serde_json::from_slice(&body).expect("only messages on stdout"));
    }
    (out, answers)
}

const EXTENSION: &str = "chrome-extension://fdhdafcfibgpogbnmablonggapohkggm/";

#[test]
fn the_extension_queues_links_with_the_referer_they_need() {
    use serde_json::json;
    let base = serve(HashMap::from([
        ("/referer/ep01/index.m3u8", playlist()),
        ("/referer/ep01/seg000.ts", b"guarded-".to_vec()),
        ("/referer/ep01/seg001.ts", b"video".to_vec()),
    ]));
    let home = Home::new("native");
    let url = format!("{base}/referer/ep01/index.m3u8?sig=abc");
    let (out, answers) = as_browser(
        &home,
        EXTENSION,
        &[
            json!({ "v": 1, "cmd": "hello" }),
            json!({ "v": 1, "cmd": "add", "links": [{
                "url": url,
                "title": "A Page",
                "referer": "https://site.example/watch",
                "origin": "https://site.example",
            }] }),
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(answers[0]["ok"], true, "{answers:?}");
    assert_eq!(answers[0]["running"], false);
    // Kept for the window to name, which would be started now.
    assert_eq!(
        answers[1],
        json!({ "ok": true, "running": false, "waiting": 1, "starting": false })
    );
    let kept = reelgene_app::to_name::waiting(home.path());
    assert_eq!(kept.len(), 1);
    let reelgene_app::to_name::Kept::Link(link) = &kept[0].1 else {
        panic!("{kept:?}")
    };
    assert_eq!(link.title.as_deref(), Some("A Page"));
    // What the browser cannot show is in the log, the link's secret not.
    let log = home.log();
    assert!(log.contains("started by the browser as "), "{log}");
    assert!(log.contains("hello: reelgene is not open"), "{log}");
    assert!(
        log.contains(&format!(
            "add 1 link ({base}/referer/ep01/index.m3u8?…): 1 kept to be named when reelgene opens"
        )),
        "{log}"
    );
    assert!(!log.contains("sig=abc"), "{log}");

    // The terminal has nowhere to name it: `run` queues it under the page's
    // title. The download only works because the Referer was kept with it.
    let out = home.run(&["run"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(reelgene_app::to_name::waiting(home.path()).is_empty());
    let file = home.path().join("downloads").join("A Page.ts");
    assert_eq!(
        std::fs::read(&file).unwrap(),
        b"guarded-video",
        "{}",
        text(&out)
    );
}

/// Only a running reelgene holds the token a page was opened with: with
/// none, an offer is refused and nothing is queued for later.
#[test]
fn an_offer_with_no_reelgene_open_is_refused() {
    use serde_json::json;
    let home = Home::new("native-offer");
    let (out, answers) = as_browser(
        &home,
        EXTENSION,
        &[json!({ "v": 1, "cmd": "offer",
            "token": "0123456789abcdef0123456789abcdef",
            "links": [{ "url": "https://cdn.example/b.m3u8" }] })],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(answers[0]["ok"], false, "{answers:?}");
    assert!(
        answers[0]["error"].as_str().unwrap().contains("not open"),
        "{answers:?}"
    );
    let out = home.run(&["list"]);
    assert!(!text(&out).contains("b.m3u8"), "{}", text(&out));
}

#[test]
fn the_extension_hears_which_playlists_look_like_adverts() {
    use serde_json::json;
    let vod = |secs: u32| {
        let mut s = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:10\n");
        for i in 0..secs / 10 {
            s.push_str(&format!("#EXTINF:10.0,\nseg{i}.ts\n"));
        }
        s.push_str("#EXT-X-ENDLIST\n");
        s.into_bytes()
    };
    let base = serve(HashMap::from([
        ("/v/main.m3u8", vod(1500)),
        ("/s/pre.m3u8", vod(30)),
        ("/ads/spot.m3u8", vod(40)),
    ]));
    let home = Home::new("native-measure");
    // The page is on the test's own server: a public page's links into the
    // local network are not measured (`browser::may_measure`).
    let link =
        |path: &str| json!({ "url": format!("{base}{path}"), "referer": format!("{base}/w") });
    let (out, answers) = as_browser(
        &home,
        EXTENSION,
        &[json!({ "v": 1, "cmd": "measure", "links": [
            link("/s/pre.m3u8"), link("/v/main.m3u8"), link("/v/gone.m3u8"), link("/ads/spot.m3u8"),
        ] })],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        answers[0],
        json!({ "ok": true, "measured": [
            { "secs": 30.0, "live": false, "verdict": "short" },
            { "secs": 1500.0, "live": false, "verdict": "video" },
            { "live": false, "verdict": "unknown" },
            { "secs": 40.0, "live": false, "verdict": "advert", "why": "ads" },
        ] }),
        "{answers:?}"
    );
}

#[test]
fn firefox_starts_the_host_with_the_manifest_and_our_id() {
    let home = Home::new("native-firefox");
    let hello = serde_json::json!({ "v": 1, "cmd": "hello" });
    let manifest =
        "/home/u/.mozilla/native-messaging-hosts/io.github.ragnarokmin0714.reelgene.json";
    let (out, answers) = as_started_by(
        &home,
        &[manifest, "reelgene@ragnarokmin0714.github.io"],
        std::slice::from_ref(&hello),
    );
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(answers[0]["ok"], true, "{answers:?}");

    let (out, answers) = as_started_by(&home, &[manifest, "other@example.com"], &[hello]);
    assert!(!out.status.success());
    assert!(answers.is_empty());
    assert!(text(&out).contains("not our extension"), "{}", text(&out));
}

#[test]
fn only_our_extension_is_answered() {
    let home = Home::new("native-other");
    let hello = serde_json::json!({ "v": 1, "cmd": "hello" });
    let (out, answers) = as_browser(
        &home,
        "chrome-extension://abcdefghijklmnopabcdefghijklmnop/",
        &[hello],
    );
    assert!(!out.status.success());
    assert!(answers.is_empty());
    assert!(text(&out).contains("not our extension"), "{}", text(&out));

    // Nonsense gets a refusal, not a crash.
    let (out, answers) = as_browser(
        &home,
        EXTENSION,
        &[serde_json::json!({ "v": 1, "cmd": "rm" })],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(answers[0]["ok"], false);
}

/// The program as released, run as Chrome runs a host (`as_chrome_starts`:
/// through cmd.exe on Windows, by the path its manifest would name) and
/// once directly, one process for each message: the file
/// `REELGENE_SHIPPED` names (the release workflow sets it; on Windows a
/// release build is a GUI program, which the debug build the other tests
/// start is not), else the one built for the tests, so that a change the
/// test no longer fits fails on every push, not only when a tag is
/// released (rc.25 and rc.26 failed so).
#[test]
fn the_shipped_program_answers_the_browser() {
    use serde_json::json;
    let program = std::env::var_os("REELGENE_SHIPPED").map_or_else(
        || PathBuf::from(env!("CARGO_BIN_EXE_reelgene")),
        PathBuf::from,
    );
    let base = serve(HashMap::from([
        ("/referer/ep01/index.m3u8", playlist()),
        ("/referer/ep01/seg000.ts", b"guarded-".to_vec()),
        ("/referer/ep01/seg001.ts", b"video".to_vec()),
        ("/show/ep01/index.m3u8", playlist()),
    ]));
    let home = Home::new("shipped");
    let url = format!("{base}/referer/ep01/index.m3u8?sig=abc");
    let link = json!({ "url": url, "title": "A Page", "referer": "https://site.example/watch" });
    // Measured from a page on the same server: a public page's link into
    // this machine is not measured unasked (`browser::may_measure`).
    let nearby =
        json!({ "url": format!("{base}/show/ep01/index.m3u8"), "referer": format!("{base}/w") });
    let ask = |message: serde_json::Value| {
        let (out, answers) = as_chrome_starts(&home, &program, EXTENSION, &[message]);
        assert!(out.status.success(), "{}", text(&out));
        assert_eq!(answers.len(), 1, "{answers:?} {}", text(&out));
        answers.into_iter().next().unwrap()
    };

    let hello = ask(json!({ "v": 1, "cmd": "hello" }));
    assert_eq!(hello["ok"], true, "{hello}");
    assert_eq!(hello["running"], false, "{hello}");
    // Where it is, for the popup to show once the browser cannot find it.
    let here = reelgene_app::browser::program_path(&program).unwrap();
    assert_eq!(hello["program"], here.display().to_string(), "{hello}");
    let (out, direct) = as_started_directly(
        &home,
        &program,
        EXTENSION,
        &[json!({ "v": 1, "cmd": "hello" })],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(direct, std::slice::from_ref(&hello), "{}", text(&out));
    // A tag's build says the tag's version.
    if let Ok(version) = std::env::var("REELGENE_VERSION") {
        assert_eq!(hello["version"], version.as_str(), "{hello}");
    }
    let measured = ask(json!({ "v": 1, "cmd": "measure", "links": [nearby] }));
    assert_eq!(measured["ok"], true, "{measured}");
    assert_eq!(measured["measured"][0]["verdict"], "video", "{measured}");
    let added = ask(json!({ "v": 1, "cmd": "add", "links": [link] }));
    assert_eq!(
        added,
        json!({ "ok": true, "running": false, "waiting": 1, "starting": false }),
        "{added}"
    );

    let log = home.log();
    assert_eq!(
        log.matches("started by the browser as ").count(),
        4,
        "{log}"
    );
    assert!(
        log.contains(": 1 kept to be named when reelgene opens"),
        "{log}"
    );
    assert!(!log.contains("sig=abc"), "{log}");
}

#[test]
fn a_window_older_than_download_gets_the_links_the_old_way() {
    use reelgene_app::handoff::{self, Handler, NOT_A_REQUEST, Reply, Valid};
    use std::sync::{Arc, Mutex};
    let home = Home::new("native-older");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _instance = reelgene_app::instance::Instance::acquire(home.path()).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    // What rc.23 and before answer a request they do not know.
    let handler: Handler = Arc::new(move |request| match request {
        Valid::Download(_) => Reply::refused(NOT_A_REQUEST),
        other => {
            log.lock().unwrap().push(other);
            Reply::ok()
        }
    });
    handoff::serve(
        rt.handle(),
        &handoff::endpoint(home.path()).unwrap(),
        handler,
    )
    .unwrap();
    let (out, answers) = as_browser(
        &home,
        EXTENSION,
        &[serde_json::json!({ "v": 1, "cmd": "add", "links": [{
            "url": "https://cdn.example/a.m3u8",
            "title": "A Page",
            "referer": "https://site.example/watch",
        }] })],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(answers[0]["ok"], true, "{answers:?}");
    let seen = seen.lock().unwrap().clone();
    let [Valid::Add(links)] = seen.as_slice() else {
        panic!("{seen:?}")
    };
    assert_eq!(links[0].title.as_deref(), Some("A Page"));
}

fn post_message(base: &str) -> serde_json::Value {
    let picture = |n: u32| {
        serde_json::json!({
            "url": format!("{base}/referer/p/{n}.jpg?sig=abc"),
            "referer": "https://site.example/",
        })
    };
    serde_json::json!({ "v": 1, "cmd": "post",
        "page": format!("{base}/post/1"),
        "title": "Spring",
        "links": [picture(1), picture(2)],
    })
}

#[test]
fn a_posts_pictures_wait_for_the_next_start_and_land_in_its_folder() {
    let picture = |n: u8| [b"\xff\xd8\xff\xe0".as_slice(), &[n]].concat();
    let base = serve(HashMap::from([
        ("/referer/p/1.jpg", picture(1)),
        ("/referer/p/2.jpg", picture(2)),
    ]));
    let home = Home::new("native-post");
    let (out, answers) = as_browser(&home, EXTENSION, &[post_message(&base)]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        answers[0],
        serde_json::json!({ "ok": true, "running": false, "waiting": 1, "starting": false })
    );
    let log = home.log();
    assert!(
        log.contains(&format!(
            "post of 2 picture(s), the first {base}/referer/p/1.jpg?…: 1 kept"
        )),
        "{log}"
    );
    assert!(!log.contains("sig=abc"), "{log}");

    // Refused without the Referer the extension saw.
    let out = home.run(&["run"]);
    assert!(out.status.success(), "{}", text(&out));
    let folder = home.path().join("downloads").join("Spring");
    for (n, name) in [(1, "01 Spring #1.jpg"), (2, "02 Spring #2.jpg")] {
        let got = std::fs::read(folder.join(name));
        assert_eq!(got.unwrap_or_default(), picture(n), "{}", text(&out));
    }
    assert!(reelgene_app::to_name::waiting(home.path()).is_empty());
}

#[test]
fn a_post_reaches_the_reelgene_running_and_an_older_one_is_said_to_be() {
    use reelgene_app::handoff::{self, Handler, NOT_A_REQUEST, Reply, Valid};
    use std::sync::{Arc, Mutex};
    for older in [false, true] {
        let home = Home::new(&format!("native-post-{older}"));
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _instance = reelgene_app::instance::Instance::acquire(home.path()).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let handler: Handler = Arc::new(move |request| {
            log.lock().unwrap().push(request);
            match older {
                true => Reply::refused(NOT_A_REQUEST),
                false => Reply::ok(),
            }
        });
        let endpoint = handoff::endpoint(home.path()).unwrap();
        handoff::serve(rt.handle(), &endpoint, handler).unwrap();
        let (_, answers) = as_browser(&home, EXTENSION, &[post_message("https://cdn.example")]);
        let seen = seen.lock().unwrap().clone();
        let [Valid::Post(post)] = seen.as_slice() else {
            panic!("asked once, for a post: {seen:?}")
        };
        assert_eq!(post.pictures.len(), 2);
        assert_eq!(answers[0]["ok"], !older, "{answers:?}");
        if older {
            let why = answers[0]["error"].as_str().unwrap();
            assert!(why.contains("older version"), "{why}");
        } else {
            assert_eq!(answers[0]["queued"], 2);
        }
    }
}

#[test]
fn the_extension_hands_links_to_the_reelgene_running() {
    use reelgene_app::handoff::{self, Handler, Reply, Valid};
    use std::sync::{Arc, Mutex};
    let home = Home::new("native-handoff");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _instance = reelgene_app::instance::Instance::acquire(home.path()).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let handler: Handler = Arc::new(move |request| {
        log.lock().unwrap().push(request);
        Reply::ok()
    });
    handoff::serve(
        rt.handle(),
        &handoff::endpoint(home.path()).unwrap(),
        handler,
    )
    .unwrap();

    let (out, answers) = as_browser(
        &home,
        EXTENSION,
        &[
            serde_json::json!({ "v": 1, "cmd": "hello" }),
            serde_json::json!({ "v": 1, "cmd": "add", "links": [{
                "url": "https://cdn.example/a.m3u8",
                "title": "A Page",
                "referer": "https://site.example/watch",
            }] }),
            serde_json::json!({ "v": 1, "cmd": "offer",
                "token": "0123456789abcdef0123456789abcdef",
                "title": "A Page",
                "links": [{
                    "url": "https://cdn.example/b.m3u8?sig=x",
                    "referer": "https://site.example/watch",
                }] }),
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(answers[0]["running"], true, "{answers:?}");
    assert_eq!(answers[1]["running"], true, "{answers:?}");
    assert_eq!(answers[2]["ok"], true, "{answers:?}");
    // One look at what arrived: a guard held across a second lock would
    // wait on itself.
    let seen = seen.lock().unwrap().clone();
    // An offer reaches the window as one, for it to check the token.
    let Valid::Offer(offer) = &seen[1] else {
        panic!("{seen:?}")
    };
    assert_eq!(offer.token, "0123456789abcdef0123456789abcdef");
    assert_eq!(offer.links[0].headers.len(), 1);
    // Download: for the window to name, not to queue as it comes.
    let Valid::Download(links) = &seen[0] else {
        panic!("{seen:?}")
    };
    assert_eq!(links[0].title.as_deref(), Some("A Page"));
    assert_eq!(
        links[0].headers,
        [(
            "Referer".to_owned(),
            "https://site.example/watch".to_owned()
        )]
    );
}
