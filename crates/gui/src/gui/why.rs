//! What a failure means and what to do about it, in each language.
//!
//! The cause comes first: a row has room for little more, and shows the rest
//! on hover. `None`: the detail, which is English, says it best; in English
//! that is most of what is not about a server's answer.

use reelgene_core::failure::FailureKind as K;

pub(super) fn en(kind: K) -> Option<&'static str> {
    Some(match kind {
        K::Network => {
            "Cannot reach the server: check the connection (and the proxy, if one is set), then retry"
        }
        K::NotFound => {
            "The server has no such file: it may be gone or have moved. Get the link again from its page"
        }
        K::Refused => {
            "The server refused: the link has most likely expired, or needs signing in. Get it again from its page"
        }
        K::Busy => {
            "The server is busy or failing: retry in a while; if it keeps happening, lower the numbers in Settings → Connections"
        }
        K::Http => "The server did not send the video: retry in a while, or get the link again",
        K::Playlist => "The playlist is incomplete or malformed: get it again from its page",
        K::Key => "The decryption key does not fit the video: get the link again from its page",
        K::WebPage => {
            "The server sent a web page, not video: the link has most likely expired. Get it again from its page"
        }
        K::NoVideo => {
            "No video found on this page: open it in the browser and let the extension look"
        }
        K::NoVideoNoYtDlp => {
            "No video found on this page: get yt-dlp in Settings → Tools and try again, or open it in the browser and let the extension look"
        }
        K::SignIn => {
            "This video needs signing in: import a cookies.txt in Settings → Tools, then try again"
        }
        K::CookiesRefused => {
            "The imported cookies do not sign in: they may have expired or be for another account. Export and import them again"
        }
        K::SeparateOnly => {
            "This site keeps picture and sound in separate files, which reelgene cannot join yet"
        }
        K::YtDlp => {
            "yt-dlp cannot read this video, most likely because the site changed: update yt-dlp in Settings → Tools, then try again"
        }
        K::Site => {
            "This site's video cannot be read, perhaps because the site changed: update reelgene, or send the video from the browser extension"
        }
        K::PastedRelative
        | K::Drm
        | K::DiskFull
        | K::TooLarge
        | K::LocalNetwork
        | K::NeedsFfmpeg
        | K::NeedsYtDlp
        | K::Unsupported
        | K::Untrusted
        | K::Queue
        | K::NewerQueue
        | K::QueueSetAside
        | K::File
        | K::Bug
        | K::CookieFile
        | K::CookieJar
        | K::NameTaken
        | K::Gone
        | K::FfmpegArchive
        | K::FfmpegChanged
        | K::FfmpegOld
        | K::FfmpegBroken
        | K::OwnYtDlp
        | K::WrongSystem
        | K::SettingsReset
        | K::SettingsFfmpeg
        | K::SettingsFfmpegCleared
        | K::SettingsYtDlp
        | K::SettingsTools
        | K::SettingsProxy
        | K::NoBrowser
        | K::Running
        | K::Other => return None,
    })
}

pub(super) fn zh_tw(kind: K) -> Option<&'static str> {
    Some(match kind {
        K::Network => "連不上伺服器：檢查網路（有設代理伺服器就一起檢查），再重試",
        K::NotFound => "伺服器上沒有這個檔案：可能已刪除或換了網址，請回原網頁重新取得網址",
        K::Refused => "伺服器拒絕了：網址多半過期，或要登入才能看，請回原網頁重新取得網址",
        K::Busy => "伺服器忙線或暫時故障：過一陣子再重試；常發生的話，把「設定 → 連線」的數字調低",
        K::Http => "伺服器沒有給影片：過一陣子再重試，還是不行就重新取得網址",
        K::Playlist => "播放清單不完整或格式不對：請回原網頁重新取得",
        K::PastedRelative => {
            "這份清單裡的網址不完整，貼上的內容接不回去：改貼播放清單的網址，或用瀏覽器擴充功能傳送"
        }
        K::Drm => "影片有 DRM 保護，reelgene 不下載這類影片",
        K::Key => "解密金鑰和影片對不上：請回原網頁重新取得網址",
        K::DiskFull => "硬碟空間不足：清出空間再重試，已下載的部分會保留",
        K::WebPage => "伺服器傳來的是網頁，不是影片：網址多半過期，請回原網頁重新取得",
        K::TooLarge => "收到的資料大得不合理，已經停止：請確認網址是影片",
        K::LocalNetwork => "網路上的影片想連到你的區域網路，reelgene 擋下來了",
        K::NeedsFfmpeg => {
            "影片中途換了格式，要有 ffmpeg 才接得起來：到「設定 → 工具」取得 ffmpeg，並開著「轉成 MP4」，再重試"
        }
        K::NeedsYtDlp => "還沒安裝 yt-dlp：到「設定 → 工具」取得",
        K::NoVideo => "這一頁找不到影片：可以用瀏覽器開啟，讓擴充功能找",
        K::NoVideoNoYtDlp => {
            "這一頁找不到影片：到「設定 → 工具」取得 yt-dlp 再試，或用瀏覽器開啟，讓擴充功能找"
        }
        K::SignIn => "這部影片要登入才能看：到「設定 → 工具」匯入 cookies.txt，再試一次",
        K::CookiesRefused => "匯入的 cookie 登入不了：可能過期，或是別的帳號，請重新匯出再匯入",
        K::SeparateOnly => "這個網站把畫面和聲音分成兩個檔案，reelgene 還不會合併這種影片",
        K::YtDlp => "yt-dlp 讀不到這部影片，多半是網站改版：到「設定 → 工具」更新 yt-dlp，再試一次",
        K::Site => "讀不到這個網站的影片，可能是網站改版：更新 reelgene，或用瀏覽器擴充功能傳送",
        K::Unsupported => "reelgene 還不支援這種影片或檔案",
        K::Untrusted => "檔案沒有通過驗證，所以沒有使用：過幾分鐘再試一次",
        K::Queue => "佇列讀不到，或存不進去：確認硬碟還有空間，資料夾可以寫入",
        K::NewerQueue => "佇列是較新版的 reelgene 建立的：請用新版開啟",
        K::QueueSetAside => "佇列檔案損壞：已改名保留，並從空的佇列開始；下載好的影片不受影響",
        K::File => "檔案讀不到，或寫不進去：確認資料夾還在、可以寫入，檔案也沒被其他程式開著",
        K::Bug => {
            "reelgene 內部出錯，是程式的問題：請到「設定」按「匯出問題回報」，把檔案傳給開發者"
        }
        K::CookieFile => {
            "這個檔案不能用：請匯出 Netscape 格式的 cookies.txt；過期的話，先重新登入再匯出"
        }
        K::CookieJar => "匯入過的 cookie 讀不出來：請重新匯入",
        K::NameTaken => "已經有同名的檔案：請換一個名稱",
        K::Gone => "檔案或下載項目已經不在了，可能被移動或刪除",
        K::FfmpegArchive => {
            "這個檔案裡沒有能用的 ffmpeg：請選 .zip 或 .tar.xz 的執行檔版本（檔名不含 shared），或直接按「取得 ffmpeg」"
        }
        K::FfmpegChanged => {
            "ffmpeg 和上次用的不一樣，所以先不執行：是你自己換的就按「重新偵測」，不是就按「取得 ffmpeg」"
        }
        K::FfmpegOld => "ffmpeg 太舊，少了安全性修正：到「設定 → 工具」更新",
        K::FfmpegBroken => "找到的 ffmpeg 不能執行：到「設定 → 工具」按「取得 ffmpeg」",
        K::OwnYtDlp => "設定裡指定了你自己的 yt-dlp：要改用 reelgene 取得的版本，先清空那一欄",
        K::WrongSystem => "沒有適合這個系統的版本，或選到別的系統用的檔案",
        K::SettingsReset => "設定檔讀不到，或格式不對：這次先用預設值",
        K::SettingsFfmpeg => {
            "設定裡指定的 ffmpeg 不能用：到「設定 → 工具」清空那一欄，再按「取得 ffmpeg」"
        }
        K::SettingsFfmpegCleared => {
            "設定裡的 ffmpeg 是壓縮檔，不是程式，已清掉這項設定：需要的話到「設定 → 工具」取得"
        }
        K::SettingsYtDlp => "設定裡的 yt-dlp 路徑、來源或金鑰不能用：到「設定 → 工具」檢查",
        K::SettingsTools => "設定裡的工具資料夾不能用，先改用預設的：到「設定 → 工具」重選",
        K::SettingsProxy => "設定裡的代理伺服器網址不對：改好設定檔裡的 proxy 再開啟",
        K::NoBrowser => "找不到 Chrome、Edge 或 Firefox：先開一次瀏覽器，再試一次",
        K::Running => "reelgene 已經開著，但叫不出它的視窗：看看系統匣，或結束它再重開",
        K::Other => return None,
    })
}
