//! Link recognition in plain message text.
//!
//! The scanner is pure and reports byte ranges rather than rewriting the
//! text, so a chat row can style and hit-test those ranges while the message
//! itself stays byte-for-byte identical.

use std::ops::Range;

/// A link found in message text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// Byte range of the link within the scanned text.
    pub range: Range<usize>,
    /// The link exactly as it appears in the text.
    pub url: String,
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
}

/// Prefixes that open a link, longest first so `https://` wins over `http://`.
const PREFIXES: [&str; 3] = ["https://", "http://", "www."];

/// Returns every link in `text`, in source order.
///
/// A link starts at `http://`, `https://` or `www.`, runs to the next
/// whitespace and loses the punctuation that ends a sentence around it:
/// trailing `.,;:!?`, quotes and closers that have no opener inside the link.
pub fn scan(text: &str) -> Vec<Link> {
    let bytes = text.as_bytes();
    let mut links = Vec::new();
    let mut ix = 0;
    while ix < bytes.len() {
        // A prefix glued to a word (`abchttp://`) is prose, not a link.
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
        let end = trim_trailing(text, ix, end);
        // The prefix alone (`https://`) is not a link.
        if end > prefix_end {
            links.push(Link {
                range: ix..end,
                url: text[ix..end].to_string(),
            });
            ix = end;
        } else {
            ix = prefix_end;
        }
    }
    links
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

    #[test]
    fn query_and_fragment() {
        let text = "см. https://example.com/a/b?q=1&x=2#frag спасибо";
        let links = scan(text);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].url, "https://example.com/a/b?q=1&x=2#frag");
        assert_eq!(&text[links[0].range.clone()], links[0].url);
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
}
