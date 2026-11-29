//! Pages reelgene opened in the browser, waiting for the extension to find
//! their video.
//!
//! A page reelgene could not read itself (its player builds the playlist's
//! link in scripts) is opened in the user's own browser with a token in its
//! fragment: `#reelgene-<32 hex digits>`. A fragment never reaches the web
//! server. The extension, seeing the token in a tab, hands that tab's
//! playlists back (`offer`); other tabs are never sent. Only a token issued
//! here, within the last half hour, is taken, and what comes back is listed
//! for the user, never queued by itself: a page that read its own token can
//! at most put links in that list.

use std::collections::HashMap;
use std::time::{Duration, Instant};
use url::Url;

/// How long a page is waited for: time to load, sit through an advert and
/// press play.
pub const WAIT: Duration = Duration::from_secs(30 * 60);
/// Pages waited for at once; the oldest goes first.
const MAX_PAGES: usize = 32;
/// The fragment's prefix, before the token.
pub const MARK: &str = "reelgene-";

/// Whether `s` is a token as issued here: 32 lowercase hex digits.
pub fn is_token(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The page with the token in its fragment, after any fragment it had.
pub fn mark(page: &Url, token: &str) -> Url {
    let mut marked = page.clone();
    let fragment = match page.fragment() {
        Some(had) if !had.is_empty() => format!("{had}&{MARK}{token}"),
        _ => format!("{MARK}{token}"),
    };
    marked.set_fragment(Some(&fragment));
    marked
}

#[derive(Debug, Default)]
pub struct Awaiting {
    pages: HashMap<String, (Url, Instant)>,
}

impl Awaiting {
    /// Wait for `page`: the link to open in the browser.
    pub fn open(&mut self, page: &Url, now: Instant) -> Result<Url, String> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|e| format!("no random numbers here: {e}"))?;
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        self.prune(now);
        if self.pages.len() >= MAX_PAGES
            && let Some(oldest) = self
                .pages
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(t, _)| t.clone())
        {
            self.pages.remove(&oldest);
        }
        let mut plain = page.clone();
        plain.set_fragment(None);
        self.pages.insert(token.clone(), (plain, now));
        Ok(mark(page, &token))
    }

    /// The page a token was issued for, while it is still waited for.
    pub fn page(&mut self, token: &str, now: Instant) -> Option<Url> {
        self.prune(now);
        self.pages.get(token).map(|(page, _)| page.clone())
    }

    fn prune(&mut self, now: Instant) {
        self.pages
            .retain(|_, (_, at)| now.saturating_duration_since(*at) < WAIT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_is_waited_for_by_its_own_token_for_half_an_hour() {
        let mut a = Awaiting::default();
        let start = Instant::now();
        let page = Url::parse("https://video.example/watch/42").unwrap();
        let opened = a.open(&page, start).unwrap();
        let token = opened.fragment().unwrap().strip_prefix(MARK).unwrap();
        assert!(is_token(token), "{token}");
        assert_eq!(opened.as_str().split('#').next(), Some(page.as_str()));
        assert_eq!(a.page(token, start + WAIT / 2), Some(page.clone()));
        assert_eq!(a.page(&"0".repeat(32), start), None, "not issued here");
        assert_eq!(a.page(token, start + WAIT), None, "too late");

        // Each opening its own token.
        let again = a.open(&page, start).unwrap();
        assert_ne!(again, opened);
    }

    #[test]
    fn a_fragment_the_page_had_stays_ahead_of_the_token() {
        let token = "0123456789abcdef0123456789abcdef";
        let page = Url::parse("https://video.example/watch#t=30").unwrap();
        assert_eq!(
            mark(&page, token).as_str(),
            format!("https://video.example/watch#t=30&reelgene-{token}")
        );
        assert!(!is_token("0123456789ABCDEF0123456789ABCDEF"));
        assert!(!is_token("0123"));
    }

    #[test]
    fn the_oldest_page_gives_way_when_too_many_wait() {
        let mut a = Awaiting::default();
        let start = Instant::now();
        let page = |n: usize| Url::parse(&format!("https://video.example/{n}")).unwrap();
        let first = a.open(&page(0), start).unwrap();
        for n in 1..=MAX_PAGES {
            a.open(&page(n), start + Duration::from_secs(n as u64))
                .unwrap();
        }
        let token = first.fragment().unwrap().strip_prefix(MARK).unwrap();
        assert_eq!(a.page(token, start + Duration::from_secs(60)), None);
        assert_eq!(a.pages.len(), MAX_PAGES);
    }
}
