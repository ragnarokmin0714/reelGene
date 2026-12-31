//! The few things that differ between Windows and Linux. Every Windows call
//! here is a plain Win32 function with no state, each with a SAFETY note.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// A program on PATH, searching absolute entries only: never the current
/// directory, which is how a planted binary would get run.
pub fn which(name: &str) -> Option<PathBuf> {
    let exe = if cfg!(windows) && !name.ends_with(".exe") {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(&exe))
        .find(|p| p.is_file())
}

/// Start a helper program and forget it; a thread reaps it so no zombie stays.
pub fn spawn_detached(mut cmd: Command) {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Ok(mut child) = cmd.spawn() {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

/// Start `program` on its own, to outlive this process and whatever started
/// it: the native host starts reelgene's window, and the browser ends the
/// host soon after its answer (Firefox, and Chrome on Windows, with the job
/// object it put the host in). None of this process's pipes go with it: the
/// browser's are its stdin and stdout.
pub fn start_apart(program: &Path) -> std::io::Result<()> {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group: what the browser sends the host's misses it.
        cmd.process_group(0);
        cmd.spawn().map(drop)
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        const ERROR_ACCESS_DENIED: i32 = 5;
        keep_std_handles_here();
        let apart = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
        cmd.creation_flags(apart | CREATE_BREAKAWAY_FROM_JOB);
        match cmd.spawn() {
            Ok(_) => Ok(()),
            // A job that allows no breakaway refuses the flag: started in it
            // then, the program may end with it.
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED) => {
                cmd.creation_flags(apart);
                cmd.spawn().map(drop)
            }
            Err(e) => Err(e),
        }
    }
}

/// Windows hands a new process every inheritable handle when it gets any,
/// and the standard ones a browser gave this process are: cleared, so the
/// browser's pipes stay with the host.
#[cfg(windows)]
fn keep_std_handles_here() {
    use windows_sys::Win32::Foundation::{
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: no pointers; a missing handle (null or invalid) is skipped,
        // and SetHandleInformation only changes the flag of one we own.
        #[allow(unsafe_code)]
        unsafe {
            let handle = GetStdHandle(which);
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

/// `path` without the verbatim `\\?\` that `canonicalize` puts before it on
/// Windows, where it can go: cmd.exe and Explorer do not take such a path, a
/// person does not expect to see one, and one never equals its plain spelling.
pub fn plain_path(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(plain) {
        Some(p) => PathBuf::from(p),
        None => path,
    }
}

/// `\\?\C:\x` as `C:\x`, `\\?\UNC\host\share\x` as `\\host\share\x`;
/// `None` for any other path, and for one the plain form would change:
/// past `MAX_PATH`, or with a name Windows trims or reserves there.
pub fn plain(path: &str) -> Option<String> {
    let rest = path.strip_prefix(r"\\?\")?;
    let plain = match rest.strip_prefix(r"UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => {
            let b = rest.as_bytes();
            let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\';
            drive.then(|| rest.to_owned())?
        }
    };
    if too_long(&plain) {
        return None;
    }
    let reserved = |name: &str| {
        let stem = name.split('.').next().unwrap_or_default().trim_end();
        let upper = stem.to_ascii_uppercase();
        matches!(
            upper.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || (upper.len() == 4
            && (upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.as_bytes()[3].is_ascii_digit())
    };
    let odd = rest.split('\\').skip(1).any(|name| {
        name.is_empty()
            || name == "."
            || name == ".."
            || name.ends_with('.')
            || name.ends_with(' ')
            || name.contains('/')
            || reserved(name)
    });
    (!odd).then_some(plain)
}

/// Past `MAX_PATH`, which counts the closing NUL.
fn too_long(path: &str) -> bool {
    path.encode_utf16().count() >= 260
}

/// What to tell Explorer to show `path`, a file selected in its folder or a
/// folder opened. Explorer takes neither a verbatim path nor a long one, and
/// shows the Documents folder instead: the nearest folder it does take then.
#[cfg(any(windows, test))]
fn for_explorer(path: &str, is_file: bool) -> String {
    let mut at = path;
    loop {
        let verbatim = at.starts_with(r"\\?\");
        // `/` is a separator to Windows, but not to Explorer.
        let shown = if verbatim {
            plain(at)
        } else {
            Some(at.replace('/', r"\"))
        };
        if let Some(shown) = shown.filter(|p| !too_long(p)) {
            // Exactly /select,"C:\path"; the usual quoting confuses it. And
            // always quoted: a comma ends an unquoted path.
            let select = if is_file && at.len() == path.len() {
                "/select,"
            } else {
                ""
            };
            return format!("{select}\"{shown}\"");
        }
        match at.rfind(['\\', '/']) {
            Some(cut) if cut > r"\\?\C:".len() => at = &at[..cut],
            _ => return format!("\"{path}\""),
        }
    }
}

/// Explorer, told `what` exactly as written.
#[cfg(windows)]
fn explorer(what: String) {
    use std::os::windows::process::CommandExt;
    let Some(root) = std::env::var_os("SystemRoot").map(PathBuf::from) else {
        return;
    };
    if root.is_absolute() {
        let mut cmd = Command::new(root.join("explorer.exe"));
        cmd.raw_arg(what);
        spawn_detached(cmd);
    }
}

/// A web page in the default browser.
pub fn open_url(url: &str) {
    #[cfg(windows)]
    explorer(format!("\"{}\"", url.replace('"', "%22")));
    #[cfg(not(windows))]
    if let Some(open) = which("xdg-open") {
        let mut cmd = Command::new(open);
        cmd.arg(url);
        spawn_detached(cmd);
    }
}

/// Show a file selected in its folder, or open a folder, in the file manager.
pub fn reveal(path: &Path) {
    #[cfg(windows)]
    explorer(for_explorer(&path.to_string_lossy(), path.is_file()));
    #[cfg(not(windows))]
    {
        let dir = if path.is_file() {
            path.parent().unwrap_or(path)
        } else {
            path
        };
        if let Some(open) = which("xdg-open") {
            let mut cmd = Command::new(open);
            cmd.arg(dir);
            spawn_detached(cmd);
        }
    }
}

/// The console this program writes to is the one of the shell it was
/// started from (`attach_console`), which reads the keyboard too.
static BORROWED: AtomicBool = AtomicBool::new(false);
/// This program opened a console of its own (`own_console`).
static OWN: AtomicBool = AtomicBool::new(false);

/// A Windows GUI program has no console. Started from one with arguments
/// (the CLI), attach to it so output shows up; harmless otherwise.
pub fn attach_console() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        // SAFETY: no pointers; fails harmlessly when there is no parent console
        // or the process already has one.
        #[allow(unsafe_code)]
        let attached = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } != 0;
        BORROWED.store(attached, Ordering::Relaxed);
    }
}

/// A console window of this program's own, before the user is asked
/// anything, when it only borrowed its shell's. A shell on Windows does not
/// wait for a GUI program: it shows its prompt again and takes what is typed
/// for a command. Everything printed from here on goes to the new window.
/// Does nothing where the terminal is this program's to read: on Linux, in a
/// build without the window.
pub fn own_console(title: &str) {
    if !BORROWED.swap(false, Ordering::Relaxed) {
        return;
    }
    #[cfg(windows)]
    match open_console(title) {
        Ok(()) => OWN.store(true, Ordering::Relaxed),
        Err(e) => {
            log::warn!("cannot open a console window: {e}");
            attach_console();
        }
    }
    #[cfg(not(windows))]
    let _ = title;
}

pub fn has_own_console() -> bool {
    OWN.load(Ordering::Relaxed)
}

/// Trade the console this process has, if any, for a new one, and point the
/// standard streams at it: `AllocConsole` leaves handles that were set alone.
#[cfg(windows)]
fn open_console(title: &str) -> std::io::Result<()> {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::System::Console::{
        AllocConsole, FreeConsole, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        SetConsoleTitleW, SetStdHandle,
    };
    let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    // SAFETY: neither takes a pointer; failing to free means there was none.
    #[allow(unsafe_code)]
    let opened = unsafe {
        FreeConsole();
        AllocConsole()
    };
    if opened == 0 {
        return Err(std::io::Error::last_os_error());
    }
    for (stream, name) in [
        (STD_INPUT_HANDLE, "CONIN$"),
        (STD_OUTPUT_HANDLE, "CONOUT$"),
        (STD_ERROR_HANDLE, "CONOUT$"),
    ] {
        let console = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(name)?;
        // SAFETY: the handle is open, and never closed: it is the stream's now.
        #[allow(unsafe_code)]
        if unsafe { SetStdHandle(stream, console.into_raw_handle()) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    // SAFETY: a NUL-terminated string that outlives the call.
    #[allow(unsafe_code)]
    unsafe {
        SetConsoleTitleW(title.as_ptr());
    }
    Ok(())
}

/// Whether to speak Chinese: the language set (`en`, `zh-TW`), else the
/// system's.
pub fn speaks_chinese(set: Option<&str>) -> bool {
    set.map(str::to_owned)
        .or_else(system_language)
        .is_some_and(|code| code.to_ascii_lowercase().starts_with("zh"))
}

/// `zh-TW`, `en-US`, … from the OS, if it says.
pub fn system_language() -> Option<String> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
        const LOCALE_NAME_MAX_LENGTH: usize = 85;
        let mut buf = [0u16; LOCALE_NAME_MAX_LENGTH];
        // SAFETY: the buffer is valid for the length passed; the call writes at
        // most that many UTF-16 units including the terminator.
        #[allow(unsafe_code)]
        let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
        let n = usize::try_from(n).ok().filter(|n| *n > 1)?;
        Some(String::from_utf16_lossy(&buf[..n - 1]))
    }
    #[cfg(not(windows))]
    {
        ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .filter_map(|k| std::env::var(k).ok())
            .find(|v| !v.is_empty() && v != "C" && v != "POSIX")
    }
}

/// Whether the user asked the system for less motion: Windows' "Animation
/// effects" off, or GNOME's `enable-animations` false.
pub fn reduced_motion() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
        };
        let mut enabled: i32 = 1;
        // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL through the pointer,
        // which points at a live i32.
        #[allow(unsafe_code)]
        let ok = unsafe {
            SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut enabled).cast(), 0)
        };
        ok != 0 && enabled == 0
    }
    #[cfg(not(windows))]
    {
        let Some(gsettings) = which("gsettings") else {
            return false;
        };
        let mut cmd = Command::new(gsettings);
        cmd.args(["get", "org.gnome.desktop.interface", "enable-animations"]);
        output_within(cmd, Duration::from_secs(1)).is_some_and(|out| out.trim() == "false")
    }
}

/// A helper's stdout, unless it takes longer than `limit`.
#[cfg_attr(windows, allow(dead_code))]
fn output_within(mut cmd: Command, limit: Duration) -> Option<String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The window a question is asked in: what is typed there is read, and
    /// what is printed goes there. Run again as a program with no console,
    /// as a released reelgene is.
    #[cfg(windows)]
    #[test]
    fn a_console_of_its_own_is_read_and_written() {
        use std::io::{BufRead, IsTerminal, Write};
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Console::{
            GetStdHandle, INPUT_RECORD, INPUT_RECORD_0, KEY_EVENT, KEY_EVENT_RECORD,
            KEY_EVENT_RECORD_0, STD_INPUT_HANDLE, WriteConsoleInputW,
        };
        const REPORT: &str = "REELGENE_TEST_OWN_CONSOLE";
        const DETACHED_PROCESS: u32 = 0x8;
        if let Some(report) = std::env::var_os(REPORT) {
            let say = |text: String| std::fs::write(&report, text).unwrap();
            if let Err(e) = open_console("reelgene") {
                return say(format!("not opened: {e}"));
            }
            let keys: Vec<INPUT_RECORD> = "1,3\r"
                .encode_utf16()
                .flat_map(|c| [(c, 1), (c, 0)])
                .map(|(c, down)| INPUT_RECORD {
                    EventType: KEY_EVENT as u16,
                    Event: INPUT_RECORD_0 {
                        KeyEvent: KEY_EVENT_RECORD {
                            bKeyDown: down,
                            wRepeatCount: 1,
                            wVirtualKeyCode: if c == 13 { 13 } else { 0 },
                            wVirtualScanCode: 0,
                            uChar: KEY_EVENT_RECORD_0 { UnicodeChar: c },
                            dwControlKeyState: 0,
                        },
                    },
                })
                .collect();
            let mut written = 0;
            // SAFETY: the records outlive the call, which is told how many.
            #[allow(unsafe_code)]
            unsafe {
                WriteConsoleInputW(
                    GetStdHandle(STD_INPUT_HANDLE),
                    keys.as_ptr(),
                    keys.len() as u32,
                    &mut written,
                );
            }
            let mut line = String::new();
            let read = std::io::stdin().lock().read_line(&mut line);
            let printed = std::io::stdout().write_all("選單\n".as_bytes());
            let ends = (
                std::io::stdin().is_terminal(),
                std::io::stdout().is_terminal(),
            );
            return say(format!(
                "{line:?} {} {} {ends:?}",
                read.is_ok(),
                printed.is_ok()
            ));
        }
        let report = std::env::temp_dir().join(format!("reelgene-console-{}", std::process::id()));
        let _ = std::fs::remove_file(&report);
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "platform::tests::a_console_of_its_own_is_read_and_written",
                "--exact",
                "--nocapture",
            ])
            .env(REPORT, &report)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(DETACHED_PROCESS)
            .spawn()
            .unwrap();
        let start = Instant::now();
        while child.try_wait().unwrap().is_none() {
            if start.elapsed() > Duration::from_secs(30) {
                let _ = child.kill();
                panic!("it still waits for an answer");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let said = std::fs::read_to_string(&report).unwrap_or_default();
        let _ = std::fs::remove_file(&report);
        assert_eq!(said, r#""1,3\r\n" true true (true, true)"#);
    }

    /// The program runs, and on its own: this process does not wait for it.
    #[test]
    fn a_program_started_apart_runs_by_itself() {
        let dir = std::env::temp_dir().join(format!("reelgene-apart-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mark = dir.join("ran");
        #[cfg(unix)]
        let program = {
            use std::os::unix::fs::PermissionsExt;
            let script = dir.join("mark.sh");
            std::fs::write(
                &script,
                format!("#!/bin/sh\nsleep 1\necho ok > '{}'\n", mark.display()),
            )
            .unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            script
        };
        #[cfg(windows)]
        let program = {
            let script = dir.join("mark.cmd");
            std::fs::write(&script, format!("@echo ok> \"{}\"\r\n", mark.display())).unwrap();
            script
        };
        let started = Instant::now();
        start_apart(&program).unwrap();
        assert!(started.elapsed() < Duration::from_secs(1), "not waited for");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !mark.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(mark.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_verbatim_path_is_said_plainly() {
        assert_eq!(
            plain(r"\\?\C:\Users\r\Downloads\reelgene\reelgene.exe").as_deref(),
            Some(r"C:\Users\r\Downloads\reelgene\reelgene.exe")
        );
        assert_eq!(
            plain(r"\\?\UNC\nas\apps\reelgene.exe").as_deref(),
            Some(r"\\nas\apps\reelgene.exe")
        );
        // Already plain, or another system's path: as it is.
        assert_eq!(plain(r"C:\Users\r\reelgene.exe"), None);
        assert_eq!(plain("/opt/reelgene/reelgene"), None);
        // Kept verbatim where the plain form would name something else.
        for verbatim in [
            r"\\?\C:\odd.\reelgene.exe",
            r"\\?\C:\odd \reelgene.exe",
            r"\\?\C:\con\reelgene.exe",
            r"\\?\C:\LPT1.txt\reelgene.exe",
            r"\\?\Volume{0b2a}\reelgene.exe",
            r"\\?\GLOBALROOT\Device\x.exe",
        ] {
            assert_eq!(plain(verbatim), None, "{verbatim}");
        }
        let long = format!(r"\\?\C:\{}\reelgene.exe", "a".repeat(250));
        assert_eq!(plain(&long), None);
    }

    #[test]
    fn explorer_is_told_a_path_it_takes() {
        let file = |p: &str| for_explorer(p, true);
        let folder = |p: &str| for_explorer(p, false);
        // A portable copy's, as queues from before 0.1.0-rc.30 keep it.
        assert_eq!(
            file(r"\\?\C:\rg\downloads\劇 第1集.mp4"),
            "/select,\"C:\\rg\\downloads\\劇 第1集.mp4\""
        );
        assert_eq!(folder(r"\\?\C:\rg\downloads"), r#""C:\rg\downloads""#);
        assert_eq!(folder(r"\\?\UNC\nas\v"), r#""\\nas\v""#);
        assert_eq!(folder(r"D:\a,b"), r#""D:\a,b""#);
        assert_eq!(file("D:/v/a.mp4"), "/select,\"D:\\v\\a.mp4\"");
        // Too long, or a name only a verbatim path can say: the folder.
        let long = "x".repeat(200);
        for start in [r"\\?\C:\v", r"C:\v"] {
            let shown = file(&format!(r"{start}\{long}\{long}.mp4"));
            assert_eq!(shown, format!(r#""C:\v\{long}""#));
        }
        assert_eq!(file(r"\\?\C:\v\con\a.mp4"), r#""C:\v""#);
        assert_eq!(folder(r"\\?\Volume{0b2a}\v"), r#""\\?\Volume{0b2a}\v""#);
    }

    #[test]
    fn which_ignores_relative_path_entries() {
        // Whatever the machine has, the result is never relative.
        if let Some(p) = which("sh") {
            assert!(p.is_absolute());
        }
        assert_eq!(which("reelgene-no-such-program"), None);
    }

    #[cfg(unix)]
    #[test]
    fn slow_helpers_are_cut_off() {
        let Some(sleep) = which("sleep") else { return };
        let mut cmd = Command::new(sleep);
        cmd.arg("5");
        let start = Instant::now();
        assert_eq!(output_within(cmd, Duration::from_millis(100)), None);
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
