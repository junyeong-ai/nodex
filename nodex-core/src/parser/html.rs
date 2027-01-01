//! Where HTML inside a Markdown body names a file: the URLs its tags hold.

use std::borrow::Cow;
use std::ops::Range;

use pulldown_cmark::{Event, Options, Parser, Tag};

/// Each construct that is not a tag, by how it opens, and what closes it.
const DECLARATIONS: [(&str, &str); 4] = [
    ("<!--", "-->"),
    ("<![CDATA[", "]]>"),
    ("<?", "?>"),
    ("<!", ">"),
];

/// Elements whose content is text up to their own closing tag.
const RAW_TEXT: [&str; 4] = ["script", "style", "textarea", "title"];

/// The bytes of every URL an `href`, `src` or `srcset` of `html` holds, as they
/// are written.
pub(crate) fn urls(html: &str) -> Vec<Range<usize>> {
    let bytes = html.as_bytes();
    let run = |from: usize, ends: &dyn Fn(u8) -> bool| {
        (from..bytes.len())
            .find(|&at| ends(bytes[at]))
            .unwrap_or(bytes.len())
    };
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(open) = html[at..].find('<').map(|open| at + open) {
        if let Some((opening, closing)) = DECLARATIONS
            .iter()
            .find(|(opening, _)| html[open..].starts_with(opening))
        {
            let inside = open + opening.len();
            at = html[inside..]
                .find(closing)
                .map_or(html.len(), |close| inside + close + closing.len());
            continue;
        }
        let name = open + 1;
        if !bytes.get(name).is_some_and(u8::is_ascii_alphabetic) {
            at = name;
            continue;
        }
        at = run(name, &|b| {
            b.is_ascii_whitespace() || matches!(b, b'/' | b'>')
        });
        let element = &html[name..at];
        loop {
            at = run(at, &|b| !b.is_ascii_whitespace() && b != b'/');
            if bytes.get(at).is_none_or(|&b| b == b'>') {
                break;
            }
            // `=` opening a name is part of it.
            let end = run(at + 1, &|b| {
                b.is_ascii_whitespace() || matches!(b, b'/' | b'>' | b'=')
            });
            let attribute = &html[at..end];
            at = run(end, &|b| !b.is_ascii_whitespace());
            if bytes.get(at) != Some(&b'=') {
                continue;
            }
            at = run(at + 1, &|b| !b.is_ascii_whitespace());
            let value = match bytes.get(at) {
                Some(&quote @ (b'"' | b'\'')) => {
                    let value = at + 1..run(at + 1, &|b| b == quote);
                    at = (value.end + 1).min(bytes.len());
                    value
                }
                _ => {
                    let value = at..run(at, &|b| b.is_ascii_whitespace() || b == b'>');
                    at = value.end;
                    value
                }
            };
            if attribute.eq_ignore_ascii_case("srcset") {
                found.extend(image_candidates(html, value));
            } else if ["href", "src"].map(|url| attribute.eq_ignore_ascii_case(url)) != [false; 2] {
                found.push(value);
            }
        }
        if RAW_TEXT.iter().any(|raw| element.eq_ignore_ascii_case(raw)) {
            at = html[at..]
                .match_indices("</")
                .map(|(close, _)| at + close)
                .find(|close| {
                    html[close + 2..]
                        .get(..element.len())
                        .is_some_and(|name| name.eq_ignore_ascii_case(element))
                })
                .unwrap_or(html.len());
        }
    }
    found
}

/// The URL of each candidate a `srcset` lists: up to whitespace, with a comma
/// closing one that states no width or density.
fn image_candidates(html: &str, list: Range<usize>) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut at = list.start;
    let separates = |c: char| c.is_ascii_whitespace() || c == ',';
    while let Some(start) = html[at..list.end].find(|c| !separates(c)).map(|n| at + n) {
        let end = html[start..list.end]
            .find(|c: char| c.is_ascii_whitespace())
            .map_or(list.end, |n| start + n);
        let url = html[start..end].trim_end_matches(',');
        found.push(start..start + url.len());
        at = match url.len() < end - start {
            true => end,
            false => html[end..list.end]
                .find(',')
                .map_or(list.end, |comma| end + comma),
        };
    }
    found
}

/// What an attribute value says once its character references are read. HTML and
/// a Markdown destination share the references, so the Markdown parser reads
/// them, with everything it alone would interpret escaped.
pub(crate) fn unescape(value: &str) -> Cow<'_, str> {
    if !value.contains('&') {
        return value.into();
    }
    let mut destination = String::from("[](<");
    for character in value.chars() {
        if matches!(character, '\\' | '<' | '>') {
            destination.push('\\');
        }
        destination.push(character);
    }
    destination.push_str(">)");
    Parser::new_ext(&destination, Options::empty())
        .find_map(|event| match event {
            Event::Start(Tag::Link { dest_url, .. }) => Some(dest_url.to_string().into()),
            _ => None,
        })
        .unwrap_or(value.into())
}

/// `value` as an attribute holds it, whichever quotes it stands in.
pub(crate) fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_urls_of_tags_are_read_and_nothing_else_is() {
        for (html, expected) in [
            ("<a href=\"a.md\">", vec!["a.md"]),
            ("<A class=x HREF = 'a b.md' >", vec!["a b.md"]),
            ("<img alt=\"x > y\" src=a.png/>", vec!["a.png/"]),
            ("<img\n  src=\"a.png\"\n  width=3>", vec!["a.png"]),
            ("<a data-href=\"no.md\" title=\"href='no.md'\">", vec![]),
            (
                "<source srcset=\"a.svg, b@2x.png 2x,c,d.png 100w\">",
                vec!["a.svg", "b@2x.png", "c,d.png"],
            ),
            ("<!-- <a href=\"no.md\"> --><a href=b.md>", vec!["b.md"]),
            (
                "<script>'<a href=\"no.md\">'</SCRIPT><a href=b.md>",
                vec!["b.md"],
            ),
            (
                "<style>/* 표 너비 */ </표></style><a href=\"가이드.md\">",
                vec!["가이드.md"],
            ),
            (
                "</a href=\"no.md\"> 1 < 2 <a href=\"unclosed.md",
                vec!["unclosed.md"],
            ),
        ] {
            let found: Vec<&str> = urls(html).into_iter().map(|at| &html[at]).collect();
            assert_eq!(found, expected, "{html}");
        }
    }

    #[test]
    fn an_escaped_value_reads_back_as_itself() {
        for value in ["a&b.md", "\"q\" 'r'.md", "a\\(1)<2>.md", "&amp;.md"] {
            assert_eq!(unescape(&escape(value)), value);
        }
        assert_eq!(unescape("a&#x2e;md"), "a.md");
    }
}
