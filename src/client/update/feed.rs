//! Fetches the GitHub releases atom feed and parses it into release tags.

use std::{io::Read, time::Duration};

use super::*;

const FEED_BYTES: u64 = 4 * 1024 * 1024;

pub(super) fn fetch_feed() -> Result<Vec<Release>, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(20))
        .build();
    let response = agent
        .get(FEED_URL)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/atom+xml")
        .call()
        .map_err(|err| format!("запрос к GitHub не удался: {err}"))?;
    let mut text = String::new();
    response
        .into_reader()
        .take(FEED_BYTES)
        .read_to_string(&mut text)
        .map_err(|err| format!("не удалось прочитать ответ: {err}"))?;
    let releases = parse_atom(&text);
    if releases.is_empty() {
        return Err("в ленте релизов нет записей".into());
    }
    Ok(releases)
}

/// Parses the `releases.atom` feed into release tags in feed order (newest
/// first). Tolerant on purpose: only `<entry>` blocks with a tag link are
/// used, everything else is ignored.
pub fn parse_atom(xml: &str) -> Vec<Release> {
    let mut releases = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<entry>") {
        let body = &rest[start + "<entry>".len()..];
        let Some(end) = body.find("</entry>") else {
            break;
        };
        if let Some(tag) = entry_tag(&body[..end]) {
            releases.push(Release { tag });
        }
        rest = &body[end + "</entry>".len()..];
    }
    releases
}

fn entry_tag(entry: &str) -> Option<String> {
    // GitHub's alternate link is the canonical release page.
    if let Some(start) = entry.find("releases/tag/") {
        let tail = &entry[start + "releases/tag/".len()..];
        let end = tail.find(['"', '<', '&']).unwrap_or(tail.len());
        let tag = tail[..end].trim();
        if !tag.is_empty() {
            return Some(tag.to_string());
        }
    }
    None
}
