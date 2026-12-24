//! The pictures of a post the user has open in the browser, as the extension
//! read them off the page (`extension/collect.js`) and the user picked them.
//!
//! Nothing here reads the page: each picture's address is its recipe
//! (`hint.url`), good for as long as the site signed it for, and only the
//! browser can get another. The site is asked the way a person reads
//! (`Resolver::gentle`): one picture at a time with a pause between them, and
//! its first refusal ends the post.

use super::{Ctx, Discovered, EpisodeRef, ItemKind, MediaKind, Resolved, Resolver};
use crate::engine::Discovery;
use crate::error::{Error, Result};
use async_trait::async_trait;
use serde_json::{Value, json};
use url::Url;

pub const ID: &str = "post";

/// Seconds between two pictures, unless the user set a pause of their own.
const PAUSE: [u8; 2] = [1, 4];

pub struct Post;

/// One picture of a post, with the headers its address needs (a Referer).
#[derive(Debug, Clone, PartialEq)]
pub struct Picture {
    pub url: Url,
    pub headers: Vec<(String, String)>,
}

/// What `Engine::discover` gives for a link: a job's worth of pictures,
/// numbered in the order given and named after the post.
pub fn discovery(title: &str, pictures: Vec<Picture>) -> Discovery {
    let alone = pictures.len() == 1;
    let episodes = pictures
        .into_iter()
        .zip(1..)
        .map(|(picture, index)| EpisodeRef {
            index,
            title: if alone {
                title.to_owned()
            } else {
                super::item_title(title, index)
            },
            hint: json!({ "url": picture.url.as_str(), "headers": picture.headers }),
            kind: ItemKind::Picture,
        })
        .collect();
    Discovery {
        resolver: ID.to_owned(),
        found: Discovered {
            title: title.to_owned(),
            spec: json!({}),
            episodes,
        },
    }
}

#[async_trait]
impl Resolver for Post {
    fn id(&self) -> &'static str {
        ID
    }

    /// Never a link's: only the extension brings these.
    fn matches(&self, _: &Url) -> bool {
        false
    }

    fn links_expire(&self) -> bool {
        true
    }

    fn gentle(&self) -> Option<[u8; 2]> {
        Some(PAUSE)
    }

    async fn discover(&self, _url: &Url, _cx: Ctx<'_>) -> Result<Discovered> {
        Err(Error::resolver(
            ID,
            "a post's pictures come from the browser extension, not a link",
        ))
    }

    async fn resolve(&self, _spec: &Value, hint: &Value, _cx: Ctx<'_>) -> Result<Resolved> {
        let url = hint
            .get("url")
            .and_then(Value::as_str)
            .and_then(|u| Url::parse(u).ok())
            .ok_or_else(|| Error::resolver(ID, "the stored job has no picture"))?;
        let headers = hint
            .get("headers")
            .and_then(|h| serde_json::from_value(h.clone()).ok())
            .unwrap_or_default();
        Ok(Resolved {
            url,
            kind: MediaKind::File,
            headers,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(n: u32) -> Picture {
        Picture {
            url: Url::parse(&format!("https://cdn.example/{n}.jpg?sig=a")).unwrap(),
            headers: vec![("Referer".into(), "https://site.example/".into())],
        }
    }

    #[test]
    fn a_post_is_numbered_in_order_and_renamed_as_a_whole() {
        let mut found = discovery("Spring", vec![picture(7), picture(3)]).found;
        let titles = |d: &Discovered| -> Vec<(i64, String)> {
            d.episodes
                .iter()
                .map(|e| (e.index, e.title.clone()))
                .collect()
        };
        assert_eq!(
            titles(&found),
            [(1, "Spring #1".to_owned()), (2, "Spring #2".to_owned())]
        );
        assert!(!found.is_single());
        assert_eq!(
            found.episodes[0].hint["url"],
            "https://cdn.example/7.jpg?sig=a"
        );
        found.retitle("Kyoto".into());
        assert_eq!(
            titles(&found),
            [(1, "Kyoto #1".to_owned()), (2, "Kyoto #2".to_owned())]
        );

        let mut one = discovery("Spring", vec![picture(1)]).found;
        assert!(one.is_single());
        one.retitle("Kyoto".into());
        assert_eq!(titles(&one), [(1, "Kyoto".to_owned())]);
    }
}
