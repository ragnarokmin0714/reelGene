//! What `-h` says: clap's own page of the commands and options, with
//! examples, in the window's language.

use clap::Command;

/// The Chinese for every command (`ZH[..].0`, its path below the program)
/// and its options, by clap's own names. A test holds it to the definition,
/// so a new option cannot go without.
type Said = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);

const ZH: &[Said] = &[
    (
        "",
        "可攜式影片下載工具：貼上網址就能下載，中斷了可以接著下載。",
        &[],
    ),
    (
        "get",
        "立刻下載：把網址排進佇列，一直做到佇列全部完成。不會問問題，適合寫在批次檔裡",
        &[
            (
                "urls",
                "影片、播放清單（.m3u8）或網頁的網址，可以一次給好幾個",
            ),
            ("ask", "先問要下載哪些影片和畫質，和直接貼網址一樣"),
            ("out", "存到哪個資料夾（預設：照設定）"),
            ("title", "自己取片名"),
            ("episodes", "要下載哪幾集，例如 `1-5,8,10-`（預設：全部）"),
            (
                "quality",
                "畫質：best（最好）、worst（最小），或高度，例如 720（預設：照設定）",
            ),
            (
                "template",
                "檔名格式，例如 \"{series}/{index} {title}\"（預設：照設定）",
            ),
            ("resolver", "指定用哪個解析器，不要依網址自動選"),
            (
                "headers",
                "多送一個標頭，例如 \"Referer: https://…\"。接著下載時也要用，所以會存在佇列裡：不想留在硬碟上的東西不要放",
            ),
            (
                "limit",
                "全部下載合計的速度上限，每秒多少，例如 500K 或 2M；0 是不限（預設：照設定）",
            ),
        ],
    ),
    (
        "add",
        "只排進佇列，先不下載",
        &[
            (
                "urls",
                "影片、播放清單（.m3u8）或網頁的網址，可以一次給好幾個",
            ),
            ("out", "存到哪個資料夾（預設：照設定）"),
            ("title", "自己取片名"),
            ("episodes", "要下載哪幾集，例如 `1-5,8,10-`（預設：全部）"),
            (
                "quality",
                "畫質：best（最好）、worst（最小），或高度，例如 720（預設：照設定）",
            ),
            (
                "template",
                "檔名格式，例如 \"{series}/{index} {title}\"（預設：照設定）",
            ),
            ("resolver", "指定用哪個解析器，不要依網址自動選"),
            (
                "headers",
                "多送一個標頭，例如 \"Referer: https://…\"。接著下載時也要用，所以會存在佇列裡：不想留在硬碟上的東西不要放",
            ),
        ],
    ),
    (
        "run",
        "開始下載佇列裡的影片，直到全部完成。按 Ctrl-C 停止，進度會保留",
        &[
            ("parallel", "同時下載幾集（預設：照設定）"),
            (
                "limit",
                "全部下載合計的速度上限，每秒多少，例如 500K 或 2M；0 是不限（預設：照設定）",
            ),
        ],
    ),
    ("list", "看佇列裡有什麼，失敗的會寫原因", &[]),
    (
        "resume",
        "把暫停或失敗的重新排進佇列：全部，或指定的一個",
        &[("job", "佇列編號，就是 list 裡 [ ] 中的數字；不寫就是全部")],
    ),
    (
        "pause",
        "暫停排隊中的，run 會跳過它們：全部，或指定的一個",
        &[("job", "佇列編號，就是 list 裡 [ ] 中的數字；不寫就是全部")],
    ),
    (
        "rm",
        "從佇列移除。沒下載完的檔案會刪掉，已經完成的會留著",
        &[
            ("job", "佇列編號，就是 list 裡 [ ] 中的數字"),
            ("delete_files", "連已經完成的檔案一起刪除"),
        ],
    ),
    (
        "doctor",
        "檢查：檔案放在哪裡、用哪個 ffmpeg 和 yt-dlp、有哪些解析器",
        &[],
    ),
    (
        "ffmpeg",
        "取得 ffmpeg（正式版，會核對公布的檢查碼），用來存成 MP4 和合併聲音",
        &[
            (
                "accept",
                "你自己換過工具資料夾裡的 ffmpeg：照現在這個用，不要重新下載",
            ),
            (
                "from",
                "匯入你自己下載的 ffmpeg：.zip 或 .tar.xz（只取裡面的 bin/ffmpeg），或程式本身",
            ),
        ],
    ),
    (
        "yt-dlp",
        "取得最新的 yt-dlp，核對官方簽章後才放進工具資料夾",
        &[
            ("check", "只檢查目前會用的 yt-dlp，不下載"),
            ("from", "匯入你自己下載的 yt-dlp，一樣會檢查"),
        ],
    ),
    (
        "cookies",
        "要登入才能看的影片用的 Cookie：看匯入了什麼、匯入 cookies.txt，或移除。只在影片要求登入時才用",
        &[],
    ),
    (
        "cookies import",
        "存一份 cookies.txt（Netscape 格式），取代之前的。匯入後請刪掉匯出的檔案，reelgene 有自己的一份",
        &[("file", "匯出的 cookies.txt")],
    ),
    ("cookies remove", "移除匯入的 Cookie", &[]),
    (
        "browser",
        "瀏覽器擴充功能：看設定好了沒、設定，或取消設定",
        &[],
    ),
    (
        "browser install",
        "寫出擴充功能的資料夾，並讓瀏覽器能叫起 reelgene",
        &[],
    ),
    ("browser remove", "取消設定，並刪掉擴充功能的資料夾", &[]),
    (
        "report",
        "在目前的資料夾存一份問題回報（設定、佇列、最近的紀錄；不含網址裡的密鑰和個人資料夾名稱）",
        &[],
    ),
    ("licenses", "顯示 reelgene 和內建字型的授權", &[]),
];

const ZH_PAGE: &str = "\
{about-with-newline}
用法：{usage}

{all-args}{after-help}";

/// The definition with `me`, the name it was started by, in its examples.
pub fn speak(cmd: Command, me: &str, chinese: bool) -> Command {
    let link = "\"https://example.com/watch/42\"";
    if !chinese {
        return cmd
            .override_usage(format!("{me} URL [OPTIONS]\n       {me} [COMMAND]"))
            .after_help(format!(
                "Examples:\n  \
             {me} {link}\n      asks which videos and qualities, then downloads them\n  \
             {me} {link} --quality 720\n      asks nothing: 720p, or the next below it\n  \
             {me} get {link} --episodes 1-5,8\n      never asks: for scripts\n\n\
             Put links in quotes. With nothing given, the window opens.\n\
             What a link takes is what `get` takes: {me} get -h"
            ));
    }
    let mut cmd = cmd;
    // Adds clap's own `-h`, `-V` and `help`, to be put in Chinese too.
    cmd.build();
    let cmd = chinese_of(cmd, "");
    cmd.override_usage(format!("{me} \"網址\" [選項]\n      {me} [指令]"))
        .after_help(format!(
            "例子：\n  \
             {me} {link}\n      先問要下載哪些影片和畫質，再下載\n  \
             {me} {link} --quality 720\n      不問，直接下載 720p；沒有的話選低一級的\n  \
             {me} get {link} --episodes 1-5,8\n      一定不會問，適合寫在批次檔裡\n\n\
             網址前後要加引號。什麼都不加就打開視窗。\n\
             直接貼網址時可以加的選項和 get 一樣：{me} get -h"
        ))
}

fn chinese_of(cmd: Command, path: &str) -> Command {
    let said = ZH.iter().find(|(at, ..)| *at == path);
    let about = said.map_or("", |(_, about, _)| about);
    let options = said.map_or(&[][..], |(.., options)| options);
    let mut cmd = cmd
        .help_template(ZH_PAGE)
        .subcommand_help_heading("指令")
        .about(about);
    let ids: Vec<_> = cmd.get_arguments().map(|a| a.get_id().clone()).collect();
    for id in ids {
        let help = match id.as_str() {
            "help" => "顯示這份說明",
            "version" => "顯示版本",
            id => options
                .iter()
                .find(|(name, _)| *name == id)
                .map_or("", |o| o.1),
        };
        cmd = cmd.mut_arg(&id, |a| {
            let heading = if a.is_positional() {
                "參數"
            } else {
                "選項"
            };
            a.help(help).help_heading(heading)
        });
    }
    let below: Vec<_> = cmd
        .get_subcommands()
        .map(|c| c.get_name().to_owned())
        .collect();
    for name in below {
        let path = format!("{path} {name}").trim().to_owned();
        cmd = cmd.mut_subcommand(&name, |c| match name.as_str() {
            "help" => c.about("顯示說明，或某個指令的說明"),
            _ => chinese_of(c, &path),
        });
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn has_chinese(s: &str) -> bool {
        s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
    }

    fn check(cmd: &Command, path: &str, seen: &mut Vec<String>) {
        seen.push(path.to_owned());
        let about = cmd.get_about().map(ToString::to_string).unwrap_or_default();
        assert!(has_chinese(&about), "`{path}`: {about:?}");
        assert!(cmd.get_long_about().is_none(), "`{path}` has a longer one");
        for arg in cmd.get_arguments() {
            let help = arg.get_help().map(ToString::to_string).unwrap_or_default();
            assert!(has_chinese(&help), "`{path}` {}: {help:?}", arg.get_id());
            assert!(arg.get_long_help().is_none(), "`{path}` {}", arg.get_id());
        }
        for sub in cmd.get_subcommands().filter(|c| c.get_name() != "help") {
            check(sub, format!("{path} {}", sub.get_name()).trim(), seen);
        }
    }

    #[test]
    fn every_command_and_option_is_explained_in_chinese() {
        let mut cmd = speak(crate::cli::Cli::command(), "reelgene", true);
        let mut seen = Vec::new();
        check(&cmd, "", &mut seen);
        // And nothing is explained that is no longer there.
        for (path, _, options) in ZH {
            assert!(seen.iter().any(|s| s == path), "no command `{path}`");
            let at = path
                .split(' ')
                .filter(|p| !p.is_empty())
                .fold(&cmd, |c, name| {
                    c.get_subcommands().find(|s| s.get_name() == name).unwrap()
                });
            for (id, _) in *options {
                assert!(
                    at.get_arguments().any(|a| a.get_id() == id),
                    "`{path}` {id}"
                );
            }
        }
        let page = cmd.render_help().to_string();
        assert!(page.contains("用法：reelgene \"網址\" [選項]\n"), "{page}");
        assert!(page.contains("例子：") && page.contains("指令:"), "{page}");
        for english in ["Usage", "Options", "Commands", "Print"] {
            assert!(!page.contains(english), "{english}: {page}");
        }
    }
}
