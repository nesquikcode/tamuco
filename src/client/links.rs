//! Link recognition in plain message text.
//!
//! The scanner is pure and reports byte ranges rather than rewriting the
//! text, so a chat row can style and hit-test those ranges while the message
//! itself stays byte-for-byte identical.

use std::ops::Range;

use uuid::Uuid;

/// The `tamuco://` scheme handled inside the client instead of the browser.
pub const TAMUCO_SCHEME: &str = "tamuco://";

/// Port assumed when a `tamuco://server/<host>` link names no port.
pub const DEFAULT_TAMUCO_PORT: u16 = 8080;

/// An in-client link target decoded from a `tamuco://` URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TamucoLink {
    /// Open the chat with this UUID.
    Chat(Uuid),
    /// Open the media viewer on the blob with this lowercase SHA-256.
    Media(String),
    /// Open the add-server dialog prefilled from this address.
    Server { host: String, port: u16 },
}

/// What a recognized link points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkKind {
    /// A web URL for the system browser.
    Web,
    /// A `tamuco://` target handled by the client.
    Tamuco(TamucoLink),
}

/// A link found in message text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// Byte range of the link within the scanned text.
    pub range: Range<usize>,
    /// The link exactly as it appears in the text.
    pub url: String,
    /// Whether the link opens in the browser or inside the client.
    pub kind: LinkKind,
}

impl Link {
    /// The URL handed to the system browser: a bare `www.` link gains an
    /// explicit `https://` scheme, anything else opens as written.
    pub fn target(&self) -> String {
        if self.url.len() >= 4 && self.url.as_bytes()[..4].eq_ignore_ascii_case(b"www.") {
            format!("https://{}", self.url)
        } else {
            self.url.clone()
        }
    }

    /// What clicking this link should open.
    pub fn kind(&self) -> &LinkKind {
        &self.kind
    }

    /// The `tamuco://` target, if this is an in-client link.
    pub fn tamuco(&self) -> Option<&TamucoLink> {
        match &self.kind {
            LinkKind::Tamuco(link) => Some(link),
            LinkKind::Web => None,
        }
    }
}

/// Prefixes that open a link, longest first so `https://` wins over `http://`.
const PREFIXES: [&str; 4] = ["tamuco://", "https://", "http://", "www."];

/// Returns every link in `text`, in source order.
///
/// A link starts at `tamuco://`, `http://`, `https://` or `www.`, runs to the
/// next whitespace and loses the punctuation that ends a sentence around it:
/// trailing `.,;:!?`, quotes and closers that have no opener inside the link.
/// A malformed `tamuco://` candidate stays plain text instead of becoming a
/// broken link.
pub fn scan(text: &str) -> Vec<Link> {
    let bytes = text.as_bytes();
    let mut links = Vec::new();
    let mut ix = 0;
    while ix < bytes.len() {
        // A prefix glued to a word (`abctamuco://`) is prose, not a link.
        if ix > 0 && bytes[ix - 1].is_ascii_alphanumeric() {
            ix += 1;
            continue;
        }
        let Some(prefix) = PREFIXES
            .iter()
            .find(|prefix| starts_with(bytes, ix, prefix))
        else {
            ix += 1;
            continue;
        };
        let prefix_end = ix + prefix.len();
        let mut end = prefix_end;
        while end < bytes.len() && !bytes[end].is_ascii_whitespace() {
            end += 1;
        }
        let raw_end = end;
        let end = trim_trailing(text, ix, raw_end);
        // The prefix alone (`https://`) is not a link.
        if end > prefix_end {
            let url = &text[ix..end];
            let kind = if prefix.eq_ignore_ascii_case(TAMUCO_SCHEME) {
                match parse_tamuco(url) {
                    // A colon trimmed off the end was the address's port
                    // separator (`host:`), not sentence punctuation, so the
                    // original candidate named no port. Keep it plain text.
                    Some(TamucoLink::Server { .. }) if text[end..raw_end].contains(':') => {
                        ix = prefix_end;
                        continue;
                    }
                    Some(target) => LinkKind::Tamuco(target),
                    None => {
                        // Keep scanning after a broken `tamuco://` candidate:
                        // its tail is ordinary text, possibly with a valid
                        // link later in the same run.
                        ix = prefix_end;
                        continue;
                    }
                }
            } else {
                LinkKind::Web
            };
            links.push(Link {
                range: ix..end,
                url: url.to_string(),
                kind,
            });
            ix = end;
        } else {
            ix = prefix_end;
        }
    }
    links
}

/// Decodes a full `tamuco://` URL. `None` means the text is not a valid link
/// and the scanner should leave it as plain text.
pub fn parse_tamuco(raw: &str) -> Option<TamucoLink> {
    let scheme = raw.get(..TAMUCO_SCHEME.len())?;
    if !scheme.eq_ignore_ascii_case(TAMUCO_SCHEME) {
        return None;
    }
    let rest = &raw[TAMUCO_SCHEME.len()..];
    // No userinfo, query or fragment; the path is exactly `kind/value`.
    if rest.contains('?') || rest.contains('#') {
        return None;
    }
    let (kind, value) = rest.split_once('/')?;
    if value.is_empty() || value.contains('/') {
        return None;
    }

    if kind.eq_ignore_ascii_case("chat") {
        Uuid::parse_str(value).ok().map(TamucoLink::Chat)
    } else if kind.eq_ignore_ascii_case("media") {
        is_sha256(value).then(|| TamucoLink::Media(value.to_ascii_lowercase()))
    } else if kind.eq_ignore_ascii_case("server") {
        parse_server(value).map(|(host, port)| TamucoLink::Server { host, port })
    } else {
        None
    }
}

/// `host` or `host:port`, with bracketed IPv6 literals. A bare host uses
/// [`DEFAULT_TAMUCO_PORT`].
fn parse_server(value: &str) -> Option<(String, u16)> {
    if value.contains('@') {
        return None;
    }
    let (host, port) = if let Some(rest) = value.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        if host.is_empty() {
            return None;
        }
        let port = if let Some(port) = after.strip_prefix(':') {
            parse_port(port)?
        } else if after.is_empty() {
            DEFAULT_TAMUCO_PORT
        } else {
            return None;
        };
        (host, port)
    } else if let Some((host, port)) = value.rsplit_once(':') {
        // An unbracketed IPv6 literal is ambiguous, so require brackets.
        if host.contains(':') {
            return None;
        }
        (host, parse_port(port)?)
    } else {
        (value, DEFAULT_TAMUCO_PORT)
    };
    if host.is_empty() || host.chars().any(char::is_whitespace) {
        return None;
    }
    Some((host.to_string(), port))
}

/// A decimal port in `1..=65535`.
fn parse_port(raw: &str) -> Option<u16> {
    let port: u16 = raw.parse().ok()?;
    (port != 0).then_some(port)
}

/// Exactly 64 hexadecimal characters, in either case.
fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Whether `bytes[ix..]` starts with `prefix`, ignoring ASCII case.
fn starts_with(bytes: &[u8], ix: usize, prefix: &str) -> bool {
    bytes.len() >= ix + prefix.len()
        && bytes[ix..ix + prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

/// Cuts sentence punctuation and unmatched closers off a link candidate.
fn trim_trailing(text: &str, start: usize, mut end: usize) -> usize {
    let bytes = text.as_bytes();
    while end > start {
        match bytes[end - 1] {
            b'.' | b',' | b';' | b':' | b'!' | b'?' => end -= 1,
            closer @ (b')' | b']' | b'}') => {
                let opener = match closer {
                    b')' => b'(',
                    b']' => b'[',
                    _ => b'{',
                };
                // A balanced pair is part of the URL; an extra closer ends the
                // sentence or the parenthetical that embedded the link.
                let opens = bytes[start..end].iter().filter(|&&b| b == opener).count();
                let closes = bytes[start..end].iter().filter(|&&b| b == closer).count();
                if closes > opens {
                    end -= 1;
                } else {
                    break;
                }
            }
            // Quotes do not pair up inside a link in practice.
            b'\'' | b'"' => end -= 1,
            _ => break,
        }
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urls(text: &str) -> Vec<String> {
        scan(text).into_iter().map(|link| link.url).collect()
    }

    const CHAT: &str = "67e55044-10b1-426f-9247-bb680e5fe0c8";
    const SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn chat_link(text: &str) -> Option<TamucoLink> {
        scan(text)
            .into_iter()
            .find_map(|link| link.tamuco().cloned())
    }

    #[test]
    fn query_and_fragment() {
        let text = "см. https://example.com/a/b?q=1&x=2#frag спасибо";
        let links = scan(text);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].url, "https://example.com/a/b?q=1&x=2#frag");
        assert_eq!(&text[links[0].range.clone()], links[0].url);
        assert_eq!(links[0].kind, LinkKind::Web);
    }

    #[test]
    fn link_inside_parentheses() {
        let text = "ссылка (https://example.com/a) тут";
        let links = scan(text);
        assert_eq!(urls(text), ["https://example.com/a"]);
        assert_eq!(&text[links[0].range.clone()], "https://example.com/a");
    }

    #[test]
    fn balanced_parentheses_stay() {
        let text = "https://en.wikipedia.org/wiki/Foo_(bar)";
        assert_eq!(urls(text), [text]);
    }

    #[test]
    fn sentence_period_is_not_part_of_the_link() {
        let text = "Открой https://example.com/page.";
        let links = scan(text);
        assert_eq!(urls(text), ["https://example.com/page"]);
        assert_eq!(links[0].range.end, text.len() - 1);
    }

    #[test]
    fn trailing_punctuation_is_trimmed() {
        assert_eq!(urls("http://a.b/c?d=e, ok"), ["http://a.b/c?d=e"]);
        assert_eq!(urls("\"https://a.b\""), ["https://a.b"]);
        assert_eq!(urls("(см. http://a.b/x)!?"), ["http://a.b/x"]);
    }

    #[test]
    fn www_links_get_a_scheme_when_opened() {
        let text = "www.example.com/path";
        let links = scan(text);
        assert_eq!(links[0].url, text);
        assert_eq!(links[0].target(), "https://www.example.com/path");
    }

    #[test]
    fn several_links_and_their_order() {
        let text = "a https://one.example b http://two.example c";
        let links = scan(text);
        assert_eq!(
            links
                .iter()
                .map(|link| link.url.as_str())
                .collect::<Vec<_>>(),
            ["https://one.example", "http://two.example"]
        );
        assert!(links[0].range.end <= links[1].range.start);
    }

    #[test]
    fn byte_ranges_survive_non_ascii_text() {
        let text = "пример https://example.com/путь";
        let links = scan(text);
        assert_eq!(&text[links[0].range.clone()], "https://example.com/путь");
    }

    #[test]
    fn non_links() {
        assert!(scan("").is_empty());
        assert!(scan("без ссылок вовсе").is_empty());
        assert!(scan("https://").is_empty());
        assert!(scan("abchttps://example.com").is_empty());
        assert!(scan("почта: user@example.com").is_empty());
    }

    #[test]
    fn tamuco_chat_media_and_server_forms() {
        assert_eq!(
            chat_link(&format!("tamuco://chat/{CHAT}")),
            Some(TamucoLink::Chat(Uuid::parse_str(CHAT).unwrap()))
        );
        assert_eq!(
            chat_link(&format!("tamuco://media/{SHA}")),
            Some(TamucoLink::Media(SHA.to_string()))
        );
        assert_eq!(
            parse_tamuco("tamuco://server/example.com:9000"),
            Some(TamucoLink::Server {
                host: "example.com".to_string(),
                port: 9000,
            })
        );
        assert_eq!(
            parse_tamuco("tamuco://server/example.com"),
            Some(TamucoLink::Server {
                host: "example.com".to_string(),
                port: DEFAULT_TAMUCO_PORT,
            })
        );
    }

    #[test]
    fn tamuco_chat_accepts_uppercase_uuid_and_scheme() {
        let upper = CHAT.to_uppercase();
        assert_eq!(
            chat_link(&format!("TAMUCO://CHAT/{upper}")),
            Some(TamucoLink::Chat(Uuid::parse_str(CHAT).unwrap()))
        );
    }

    #[test]
    fn tamuco_media_normalises_and_validates_the_digest() {
        let upper = SHA.to_uppercase();
        assert_eq!(
            parse_tamuco(&format!("tamuco://media/{upper}")),
            Some(TamucoLink::Media(SHA.to_string()))
        );
        // 63 and 65 hex characters, and a non-hex character.
        assert_eq!(parse_tamuco(&format!("tamuco://media/{}", &SHA[1..])), None);
        assert_eq!(parse_tamuco(&format!("tamuco://media/{SHA}0")), None);
        assert_eq!(
            parse_tamuco(&format!("tamuco://media/{}", "g".repeat(64))),
            None
        );
    }

    #[test]
    fn tamuco_rejects_bad_ports_and_ipv6() {
        assert_eq!(parse_tamuco("tamuco://server/host:0"), None);
        assert_eq!(parse_tamuco("tamuco://server/host:65536"), None);
        assert_eq!(parse_tamuco("tamuco://server/host:abc"), None);
        assert_eq!(parse_tamuco("tamuco://server/host:"), None);
        assert_eq!(parse_tamuco("tamuco://server/:8080"), None);
        // An unbracketed IPv6 literal is ambiguous.
        assert_eq!(parse_tamuco("tamuco://server/::1:8080"), None);
        assert_eq!(
            parse_tamuco("tamuco://server/[::1]:8080"),
            Some(TamucoLink::Server {
                host: "::1".to_string(),
                port: 8080,
            })
        );
        assert_eq!(
            parse_tamuco("tamuco://server/[2001:db8::1]"),
            Some(TamucoLink::Server {
                host: "2001:db8::1".to_string(),
                port: DEFAULT_TAMUCO_PORT,
            })
        );
        assert_eq!(parse_tamuco("tamuco://server/[::1"), None);
    }

    #[test]
    fn tamuco_rejects_bad_chat_and_extra_paths() {
        assert_eq!(parse_tamuco("tamuco://chat/not-a-uuid"), None);
        assert_eq!(parse_tamuco(&format!("tamuco://chat/{CHAT}/extra")), None);
        assert_eq!(parse_tamuco(&format!("tamuco://chat/{CHAT}?x=1")), None);
        assert_eq!(parse_tamuco(&format!("tamuco://chat/{CHAT}#frag")), None);
        assert_eq!(parse_tamuco("tamuco://unknown/value"), None);
        assert_eq!(parse_tamuco("tamuco://chat/"), None);
        // Userinfo is not part of the grammar.
        assert_eq!(parse_tamuco("tamuco://server/user@host:8080"), None);
    }

    #[test]
    fn malformed_tamuco_stays_plain_text() {
        assert!(scan("tamuco://chat/not-a-uuid").is_empty());
        assert!(scan(&format!("tamuco://media/{}", "z".repeat(64))).is_empty());
        assert!(scan("tamuco://server/:8080").is_empty());
        // The trailing colon was a port separator with no port, not
        // punctuation; dropping it would silently open the default port.
        assert!(scan("tamuco://server/example.com:").is_empty());
    }

    #[test]
    fn glued_tamuco_prefix_is_not_a_link() {
        assert!(scan(&format!("abctamuco://chat/{CHAT}")).is_empty());
        assert!(scan(&format!("xtamuco://server/host:9000")).is_empty());
    }

    #[test]
    fn tamuco_links_lose_trailing_sentence_punctuation() {
        let text = format!("см. tamuco://server/example.com:9000, спасибо");
        let links = scan(&text);
        assert_eq!(links.len(), 1);
        assert_eq!(
            &text[links[0].range.clone()],
            "tamuco://server/example.com:9000"
        );
        assert_eq!(
            links[0].tamuco(),
            Some(&TamucoLink::Server {
                host: "example.com".to_string(),
                port: 9000,
            })
        );

        // A colon after a chat link is punctuation and is trimmed, unlike a
        // colon after a server link (which would be an empty port).
        let text = format!("tamuco://chat/{CHAT}: описание");
        let links = scan(&text);
        assert_eq!(links.len(), 1);
        assert_eq!(
            &text[links[0].range.clone()],
            format!("tamuco://chat/{CHAT}")
        );
    }

    #[test]
    fn mixed_web_and_tamuco_links_keep_source_order() {
        let text = format!("a https://one.example b tamuco://chat/{CHAT} c www.two.example");
        let links = scan(&text);
        assert_eq!(links.len(), 3);
        assert_eq!(links[0].kind, LinkKind::Web);
        assert!(matches!(
            &links[1].kind,
            LinkKind::Tamuco(TamucoLink::Chat(_))
        ));
        assert_eq!(links[2].kind, LinkKind::Web);
        assert!(links[0].range.end <= links[1].range.start);
        assert!(links[1].range.end <= links[2].range.start);
    }
}
