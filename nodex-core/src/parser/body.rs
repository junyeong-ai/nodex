use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd};
use regex::Regex;
use std::mem;
use std::ops::Range;
use std::sync::OnceLock;

use crate::config::ParserConfig;
use crate::model::RawEdge;

/// The byte range of `content[start..end]` with surrounding whitespace
/// excluded — the slice a padded capture is (`[[ a ]]` → `a`). `None`
/// when the span is entirely whitespace, which is no reference at all.
///
/// One answer, so extraction and rewriting cannot hold different ones:
/// this is the slice the builder binds as an edge, the slice it asks the
/// protected-surface verdict about, and the slice a rewrite replaces.
/// Asked of the untrimmed capture instead, the verdict would be about
/// bytes the reference does not consist of — a difference no surface
/// delimited by non-whitespace can show, which is a property of the
/// surfaces rather than of the question.
pub(crate) fn trim_span(content: &str, start: usize, end: usize) -> Option<(usize, usize)> {
    let slice = &content[start..end];
    let trimmed = slice.trim();
    if trimmed.is_empty() {
        return None;
    }
    let offset = trimmed.as_ptr() as usize - slice.as_ptr() as usize;
    Some((start + offset, start + offset + trimmed.len()))
}

/// Every reference the body makes: a Markdown link or image, or the URL of an
/// HTML tag, that names a file with a configured extension; then each wikilink
/// and custom pattern `ProtectedSurfaces` admits — the verdict the reference
/// rewriter consults, so the two never disagree.
pub fn extract_links(body: &str, config: &ParserConfig) -> Vec<RawEdge> {
    extract_links_prepared(body, config, &compile_patterns(&config.link_patterns))
}

pub(crate) fn extract_links_prepared(
    body: &str,
    config: &ParserConfig,
    compiled_patterns: &[(Regex, String, bool)],
) -> Vec<RawEdge> {
    let mut edges = Vec::new();
    let line_offsets = compute_line_offsets(body);

    for link in links(body) {
        edges.extend(process_link_target(
            &link.url,
            crate::model::ReferenceLocation::Body {
                start_line: line_for_offset(&line_offsets, link.range.start),
                end_line: line_for_offset(&line_offsets, link.range.end.saturating_sub(1)),
            },
            &config.extensions,
        ));
    }

    // Only when wikilink / custom patterns are configured: a
    // line-by-line regex scan. A capture is an edge only when the shared
    // protection verdict admits it — code *blocks* are always opaque, an
    // inline code *span* yields only its full-content match to a
    // `code_spans` pattern. Sharing `ProtectedSurfaces` with the
    // reference rewriter is what keeps extraction and rewriting in
    // lockstep: the builder must never bind an edge the rewriter would
    // refuse to touch (a wikilink inside `` `[[x]]` `` is sample text,
    // not a reference).
    let needs_line_pass = config.wikilink_enabled || !compiled_patterns.is_empty();
    if needs_line_pass {
        let protected = ProtectedSurfaces::of_body(body);
        let wikilink_re = config.wikilink_enabled.then(wikilink_regex);
        let mut scanned: Vec<(usize, RawEdge)> = Vec::new();

        for (idx, line) in body.lines().enumerate() {
            let line_start = line_offsets[idx];
            let mut push_capture = |m: regex::Match<'_>, relation: &str, syntax| {
                // The slice bound is the trimmed one, so it is the trimmed
                // one the surface verdict is asked about: a capture is a
                // reference where its own bytes are, not where the
                // whitespace around them is.
                let Some((start, end)) =
                    trim_span(body, line_start + m.start(), line_start + m.end())
                else {
                    return;
                };
                if !protected.in_prose(start, end) {
                    return;
                }
                scanned.push((
                    start,
                    RawEdge {
                        syntax,
                        target_path: body[start..end].to_string(),
                        relation: relation.to_string(),
                        location: crate::model::ReferenceLocation::Body {
                            start_line: idx + 1,
                            end_line: idx + 1,
                        },
                    },
                ));
            };

            if let Some(re) = wikilink_re {
                for caps in re.captures_iter(line) {
                    if let Some(m) = caps.get(1) {
                        push_capture(
                            m,
                            "references",
                            crate::model::edge::ReferenceSyntax::Wikilink,
                        );
                    }
                }
            }
            for (regex, relation, _) in compiled_patterns {
                for caps in regex.captures_iter(line) {
                    if let Some(m) = caps.get(1) {
                        push_capture(m, relation, crate::model::edge::ReferenceSyntax::Pattern);
                    }
                }
            }
        }

        for (regex, relation, code_spans) in compiled_patterns {
            if !code_spans {
                continue;
            }
            for (start, end, context_end) in protected.citation_spans(body, regex) {
                let target = body[start..end].trim();
                if target.is_empty() {
                    continue;
                }
                scanned.push((
                    start,
                    RawEdge {
                        syntax: crate::model::edge::ReferenceSyntax::Pattern,
                        target_path: target.to_string(),
                        relation: relation.to_string(),
                        location: crate::model::ReferenceLocation::Body {
                            start_line: line_for_offset(&line_offsets, start),
                            end_line: line_for_offset(&line_offsets, context_end.saturating_sub(1)),
                        },
                    },
                ));
            }
        }

        // Prose is read line by line and citations span by span, so the
        // order references are *found* in is the order of the passes.
        // Document order is the order they are *in*, and the only one a
        // reader of the graph can predict.
        scanned.sort_by_key(|(at, _)| *at);
        edges.extend(scanned.into_iter().map(|(_, edge)| edge));
    }

    edges
}

fn process_link_target(
    dest: &str,
    location: crate::model::ReferenceLocation,
    extensions: &[String],
) -> Option<RawEdge> {
    let path = super::destination::LocalDestination::parse(dest)?.path;
    if !extensions.iter().any(|ext| path.ends_with(ext)) {
        return None;
    }
    Some(RawEdge {
        syntax: crate::model::edge::ReferenceSyntax::Markdown,
        target_path: path,
        relation: "references".to_string(),
        location,
    })
}

pub(crate) fn compile_patterns(
    patterns: &[crate::config::LinkPattern],
) -> Vec<(Regex, String, bool)> {
    patterns
        .iter()
        .map(|p| {
            let regex =
                Regex::new(&p.pattern).expect("link patterns are validated by Config::load");
            (regex, p.relation.clone(), p.code_spans)
        })
        .collect()
}

/// `[[<target>]]` or `[[<target>|<display>]]`, group 1 the target.
/// Compiled once per process. The single definition of the wikilink
/// syntax — shared with the reference rewriter so extraction and
/// rewriting can never disagree on what a wikilink is.
pub(crate) fn wikilink_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\[\[([^\[\]|\n]+?)(?:\|[^\]\n]*)?\]\]").expect("static regex compiles")
    })
}

/// Byte offsets where each line begins.
fn compute_line_offsets(body: &str) -> Vec<usize> {
    let mut offsets = vec![0usize];
    for (i, b) in body.bytes().enumerate() {
        if b == b'\n' {
            offsets.push(i + 1);
        }
    }
    offsets
}

/// 1-indexed line number for `byte_offset`. O(log n).
fn line_for_offset(line_offsets: &[usize], byte_offset: usize) -> usize {
    match line_offsets.binary_search(&byte_offset) {
        Ok(idx) => idx + 1,
        Err(idx) => idx,
    }
}

/// The grammar a destination is spelled in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Spelled {
    Markdown,
    Html,
}

/// One place a body names a file by URL.
struct Link {
    /// The link, image or tag, through the definition supplying its URL.
    range: Range<usize>,
    /// The URL, its escapes read.
    url: String,
    /// The bytes that spell the URL.
    spelling: Option<Range<usize>>,
    spelled: Spelled,
}

/// What a body is read as beyond CommonMark: a footnote, whose definition is
/// text that can hold a link.
const MARKDOWN: Options = Options::ENABLE_FOOTNOTES;

/// Every link, image and HTML tag of `body` that holds a URL.
///
/// A body with footnotes is read both ways, and a link of either is one. With
/// footnotes, the parser lets go of a link whose text holds a mark,
/// `[a[^1]](a.md)`, and of a note that is a path alone. As CommonMark,
/// `[^1]: [a](a.md)` defines a reference to the whole note, which the link in
/// it stands in place of. What is code is asked of the reading with footnotes
/// alone, as [`ProtectedSurfaces`] does for a rewrite.
fn links(body: &str) -> Vec<Link> {
    let mut found = links_read_as(body, Options::empty());
    if body.contains("[^") {
        let noted: Vec<Link> = (links_read_as(body, MARKDOWN).into_iter())
            .filter(|link| !found.iter().any(|known| known.spelling == link.spelling))
            .collect();
        let holds = |note: &Link, link: &Link| {
            (note.spelling.as_ref().zip(link.spelling.as_ref()))
                .is_some_and(|(note, link)| note.start <= link.start && link.end <= note.end)
        };
        let code = ProtectedSurfaces::of_body(body);
        found.retain(|known| {
            let spelling = known.spelling.as_ref();
            spelling.is_none_or(|at| code.in_prose(at.start, at.end))
                && !noted.iter().any(|link| holds(known, link))
        });
        found.extend(noted);
        found.sort_by_key(|link| link.range.start);
    }
    found
}

/// The links of `body` as Markdown with `options` reads it.
///
/// An autolink is not one of them. `<foo:old.md>` is a URI by the grammar that
/// admits it — CommonMark requires the scheme — and it has no destination to
/// rewrite, only its own text.
fn links_read_as(body: &str, options: Options) -> Vec<Link> {
    let mut found: Vec<Link> = Vec::new();
    // Every link and image the parser has open, innermost last, carrying for an
    // inline one the running end of its label (the byte just before `]`). A
    // stack because a label can hold a link: `[![logo](a.png)](b.md)`.
    let mut open: Vec<Option<(usize, String)>> = Vec::new();
    // The lines of the HTML block the parser is in. A tag can span them, and
    // what stands between them in a quote or a list is not part of it.
    let mut html: Vec<Range<usize>> = Vec::new();
    let mut events = Parser::new_ext(body, options).into_offset_iter();
    while let Some((event, range)) = events.next() {
        match event {
            Event::Start(
                Tag::Link {
                    link_type,
                    dest_url,
                    id,
                    ..
                }
                | Tag::Image {
                    link_type,
                    dest_url,
                    id,
                    ..
                },
            ) => {
                // Past the `[` or `![` the label opens with.
                let label = range.start + 1 + usize::from(body[range.start..].starts_with('!'));
                open.push((link_type == LinkType::Inline).then(|| (label, dest_url.to_string())));
                // A reference link carries its URL in a `[label]: url`
                // definition, matched by a label CommonMark compares under
                // Unicode case folding, which the parser does.
                if let Some(definition) = events.reference_definitions().get(&id)
                    && matches!(
                        link_type,
                        LinkType::Reference | LinkType::Collapsed | LinkType::Shortcut
                    )
                {
                    found.push(Link {
                        range: range.start..range.end.max(definition.span.end),
                        url: dest_url.to_string(),
                        spelling: definition_destination_span(body, &definition.span),
                        spelled: Spelled::Markdown,
                    });
                }
            }
            Event::End(TagEnd::Link | TagEnd::Image) => {
                if let Some((label_end, url)) = open.pop().flatten() {
                    found.push(Link {
                        spelling: destination_span(body, label_end + 2, range.end - 1),
                        range: range.clone(),
                        url,
                        spelled: Spelled::Markdown,
                    });
                }
                // A closed link is part of the enclosing label's text.
                extend_label(&mut open, range.end);
            }
            Event::Html(_) => html.push(range),
            Event::End(TagEnd::HtmlBlock) => found.extend(html_links(body, &mem::take(&mut html))),
            other => {
                if let Event::InlineHtml(text) = &other {
                    found.extend(html_links(body, &lines_of(body, range.clone(), text)));
                }
                // Extend the label end past any inline child (text, emphasis,
                // code, …) so it lands on the `]`.
                if !matches!(other, Event::Start(_)) {
                    extend_label(&mut open, range.end);
                }
            }
        }
    }
    found.sort_by_key(|link| link.range.start);
    found
}

/// Where each line of `text` stands in `range` of `body`. The parser leaves out
/// what opens a line there in a quote or a list, which is no part of the tag.
fn lines_of(body: &str, range: Range<usize>, text: &str) -> Vec<Range<usize>> {
    let mut at = range.start;
    (body[range]
        .split_inclusive('\n')
        .zip(text.split_inclusive('\n')))
    .map(|(line, said)| {
        at += line.len();
        at - said.len()..at
    })
    .collect()
}

/// The links of one run of HTML, whose text stands in `body` in `pieces`.
fn html_links(body: &str, pieces: &[Range<usize>]) -> Vec<Link> {
    let text: String = pieces.iter().map(|piece| &body[piece.clone()]).collect();
    let in_body = |range: Range<usize>| {
        let mut before = 0;
        pieces.iter().find_map(|piece| {
            let here = before..before + piece.len();
            before = here.end;
            (here.start <= range.start && range.end <= here.end).then(|| {
                piece.start + range.start - here.start..piece.start + range.end - here.start
            })
        })
    };
    super::html::urls(&text)
        .into_iter()
        .filter_map(|url| {
            // A URL over two lines names no file.
            let spelling = in_body(url)?;
            Some(Link {
                range: spelling.clone(),
                url: super::html::unescape(&body[spelling.clone()]).into_owned(),
                spelling: Some(spelling),
                spelled: Spelled::Html,
            })
        })
        .collect()
}

/// One destination that names a file: the byte span that spells it and the
/// path that spelling names.
///
/// The two are not the same text. A destination *encodes* a path —
/// `old&#x2e;md` and `a\(1\).md` are how CommonMark spells `old.md` and
/// `a(1).md` — so the builder binds what the parser decoded, while a
/// rewrite has to replace the bytes that did the spelling. Reading the
/// spelling as if it were the path is how a rename reported success over
/// links it never repointed: the edge was bound from one text and looked
/// for in another.
pub(crate) struct Destination {
    /// The whole spelling, pointy brackets, title and quotes excluded — so a
    /// rewrite repoints the destination and leaves the rest of the link
    /// verbatim. The `#fragment` is inside it: which bytes spell the
    /// fragment marker is a fact about the decoded text, not the source
    /// (the `#` in `old&#x2e;md` opens an entity), so the split is made
    /// where it is knowable and the rewriter re-renders both halves.
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// The decoded local file path.
    pub(crate) path: String,
    /// Query and fragment, with their delimiters, or empty.
    pub(crate) suffix: String,
    pub(crate) spelled: Spelled,
}

impl Destination {
    /// Every destination in a whole document, offset into it: the
    /// frontmatter is split off once here, so no caller re-splits a body
    /// whose first line is an `---` hrule.
    ///
    /// The links [`extract_links`] binds edges from, each destination once: a
    /// definition several links use is one, and one no link uses is none.
    pub(crate) fn in_document(content: &str) -> Vec<Self> {
        let body_start = match crate::parser::frontmatter::split_frontmatter(content) {
            Ok((Some(_), body)) => content.len() - body.len(),
            _ => 0,
        };
        let mut seen = std::collections::BTreeSet::new();
        links(&content[body_start..])
            .into_iter()
            .filter_map(|link| {
                let spelling = link.spelling?;
                let local = super::destination::LocalDestination::parse(&link.url)?;
                seen.insert(spelling.start).then(|| Self {
                    start: body_start + spelling.start,
                    end: body_start + spelling.end,
                    suffix: local.suffix.to_string(),
                    path: local.path,
                    spelled: link.spelled,
                })
            })
            .collect()
    }
}

/// Extend the innermost open inline link's label end past `to`. Every
/// inline child is part of the label, so `label_end` ends up on the `]`.
fn extend_label(open: &mut [Option<(usize, String)>], to: usize) {
    if let Some((label_end, _)) = open.iter_mut().rev().flatten().next() {
        *label_end = (*label_end).max(to);
    }
}

/// The destination span of a `[label]: <url> "title"` reference
/// definition. The URL follows the colon that ends `[label]:` and is
/// parsed by the same grammar as an inline destination.
fn definition_destination_span(content: &str, def_span: &Range<usize>) -> Option<Range<usize>> {
    let bytes = content.as_bytes();
    let colon = find_unescaped(content, def_span.start, def_span.end, b']')?;
    if bytes.get(colon + 1) != Some(&b':') {
        return None;
    }
    destination_span(content, colon + 2, def_span.end)
}

/// The span of a destination URL within `content[start..limit)`: skip
/// leading whitespace, then take the pointy `<…>` body or the plain run
/// up to the next whitespace. Brackets and title stay outside, so a
/// rewrite repoints the destination and leaves the link's syntax
/// verbatim. Shared by inline links and reference definitions so both
/// resolve identically.
fn destination_span(content: &str, start: usize, limit: usize) -> Option<Range<usize>> {
    let bytes = content.as_bytes();
    let limit = limit.min(content.len());
    let mut i = start;
    while i < limit && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= limit {
        return None;
    }
    let (start, j) = if bytes[i] == b'<' {
        let s = i + 1;
        (s, find_unescaped(content, s, limit, b'>').unwrap_or(limit))
    } else {
        // Whitespace is what ends a plain destination, and whitespace is
        // not escapable, so the run is read as it stands.
        let s = i;
        let mut j = s;
        while j < limit && !bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        (s, j)
    };
    (start < j).then_some(start..j)
}

/// The offset of the first `byte` in `content[from..limit)` that a
/// backslash does not escape, or `None`.
///
/// Escapes belong to the grammar the decoder reads, so a scanner reading
/// raw bytes cuts a span the decoder never would: the `>` in
/// `<a\>b.md>` closes nothing and the `]` in `[a\]b]:` ends no label.
/// Both cuts left the rewriter holding a fragment of a destination whose
/// decoded path the builder had bound, so the reference could not be
/// repointed — including one this crate writes itself, since a pointy
/// spelling escapes exactly these.
fn find_unescaped(content: &str, from: usize, limit: usize, byte: u8) -> Option<usize> {
    let bytes = content.as_bytes();
    let mut i = from;
    while i < limit {
        if bytes[i] == b'\\' {
            i += 2;
        } else if bytes[i] == byte {
            return Some(i);
        } else {
            i += 1;
        }
    }
    None
}

/// One inline code span: the byte range of its markup (backticks
/// included) plus the content pulldown-cmark parsed out of it.
pub(crate) struct InlineCodeSpan {
    start: usize,
    end: usize,
    /// The source range between the delimiter runs — the span's own text,
    /// addressable in the document. Taken from the source rather than from
    /// the parser's rendering of it, which folds line breaks and drops a
    /// padding space, so a rewrite can name exactly the bytes it replaces.
    inner: (usize, usize),
}

/// The two surfaces a regex capture is judged against before it may be
/// treated as a reference — by link extraction and by the reference
/// rewriter alike, so the builder never binds an edge the rewriter
/// would refuse to touch. Code *blocks* (fenced or indented) are always
/// opaque. An inline code *span* is opaque too, except to a
/// `code_spans` pattern whose capture is the span's **entire content**
/// — the corpus shape where `` `adr-001` `` IS the citation, while a
/// partial match inside `` `just adr-tool` `` stays sample text.
pub(crate) struct ProtectedSurfaces {
    /// Every `(start, end)` byte range pulldown-cmark classifies as a code
    /// block, fenced or indented. The one answer to where code is, read by
    /// link extraction and the rewriter alike.
    pub(crate) blocks: Vec<(usize, usize)>,
    spans: Vec<InlineCodeSpan>,
}

impl ProtectedSurfaces {
    /// The surfaces of a body, as given.
    ///
    /// Only a body is ever parsed, whichever a caller holds, because the
    /// markdown structure of "frontmatter then body" is not the structure
    /// of the body: a fence inside a YAML block scalar opens a code block
    /// that swallows everything after it. Both readers of this verdict
    /// reach it through here or through [`Self::of_document`], so the
    /// builder cannot bind a reference the rewriter then refuses to touch
    /// for a reason the builder never saw.
    ///
    /// Which one a caller wants is the caller's to say. A body that opens
    /// with an `---` hrule is indistinguishable from a document with
    /// frontmatter — the split is a fence-line reader, not a YAML one — so
    /// a constructor that guessed would split an already-split body a
    /// second time and hide the rest of it from one side only.
    pub(crate) fn of_body(body: &str) -> Self {
        Self::of_body_at(body, 0)
    }

    /// The surfaces of a whole document: its body's, offset into it.
    pub(crate) fn of_document(content: &str) -> Self {
        let body_start = match crate::parser::frontmatter::split_frontmatter(content) {
            Ok((Some(_), body)) => content.len() - body.len(),
            _ => 0,
        };
        Self::of_body_at(&content[body_start..], body_start)
    }

    fn of_body_at(body: &str, offset: usize) -> Self {
        let parser = Parser::new_ext(body, MARKDOWN);
        let mut blocks = Vec::new();
        let mut spans = Vec::new();
        let mut open: Option<usize> = None;
        for (event, range) in parser.into_offset_iter() {
            let (start, end) = (offset + range.start, offset + range.end);
            match event {
                Event::Start(Tag::CodeBlock(_)) => open = Some(start),
                Event::End(TagEnd::CodeBlock) => {
                    if let Some(opened) = open.take() {
                        blocks.push((opened, end));
                    }
                }
                Event::Code(_) => {
                    let fence = body[range.clone()]
                        .bytes()
                        .take_while(|b| *b == b'`')
                        .count();
                    spans.push(InlineCodeSpan {
                        start,
                        end,
                        inner: (start + fence, end - fence),
                    });
                }
                _ => {}
            }
        }
        Self { blocks, spans }
    }

    /// Whether a capture at `[start, end)` sits in prose — outside every
    /// code block and every inline code span.
    ///
    /// A line scan asks this and nothing else: a span is one text, and
    /// whether it is a citation is a question about the whole of it, which
    /// [`Self::citations`] asks of the span's own bytes.
    pub(crate) fn in_prose(&self, start: usize, end: usize) -> bool {
        let overlaps = |s: usize, e: usize| start < e && end > s;
        !self.blocks.iter().any(|&(s, e)| overlaps(s, e))
            && !self.spans.iter().any(|s| overlaps(s.start, s.end))
    }

    /// Every inline code span `re` accounts for the whole of, as the
    /// absolute range of its capture.
    ///
    /// The pattern is matched against the span's own text, so `^` and `$`
    /// mean the span — the reading `code_spans` invites, and the one a
    /// line scan cannot give, since a span's text is never at the start of
    /// its line. A match that leaves any of the span unexplained means the
    /// span is sample code (`just adr-tool`), not a citation.
    pub(crate) fn citations(&self, content: &str, re: &regex::Regex) -> Vec<(usize, usize)> {
        self.citation_spans(content, re)
            .into_iter()
            .map(|(start, end, _)| (start, end))
            .collect()
    }

    fn citation_spans(&self, content: &str, re: &regex::Regex) -> Vec<(usize, usize, usize)> {
        self.spans
            .iter()
            .filter(|span| {
                !self
                    .blocks
                    .iter()
                    .any(|&(s, e)| span.start < e && span.end > s)
            })
            .filter_map(|span| {
                let (from, to) = span.inner;
                let text = &content[from..to];
                let caps = re.captures(text)?;
                let (whole, capture) = (caps.get(0)?, caps.get(1)?);
                (whole.as_str() == text.trim())
                    .then(|| (from + capture.start(), from + capture.end(), span.end))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LinkPattern;

    fn cfg() -> ParserConfig {
        ParserConfig::default()
    }

    fn cfg_with_patterns(patterns: Vec<LinkPattern>) -> ParserConfig {
        ParserConfig {
            link_patterns: patterns,
            ..ParserConfig::default()
        }
    }

    fn cfg_with_wikilinks() -> ParserConfig {
        ParserConfig {
            wikilink_enabled: true,
            ..ParserConfig::default()
        }
    }

    #[test]
    fn extract_markdown_links() {
        let body = "See [ADR 1](docs/decisions/0001-auth.md) for details.\n\
                     Also [external](https://example.com).";
        let edges = extract_links(body, &cfg());
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target_path, "docs/decisions/0001-auth.md");
        assert_eq!(edges[0].relation, "references");
    }

    #[test]
    fn skip_links_in_fenced_code_blocks() {
        let body = "```\n[not a link](fake.md)\n```\n\n[real](real.md)";
        let edges = extract_links(body, &cfg());
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target_path, "real.md");
    }

    #[test]
    fn skip_links_in_indented_code_blocks() {
        let body = "    [not a link](fake.md)\n\n[real](real.md)";
        let edges = extract_links(body, &cfg());
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target_path, "real.md");
    }

    #[test]
    fn skip_links_in_tilde_fence() {
        let body = "~~~\n[not](fake.md)\n~~~\n\n[real](real.md)";
        let edges = extract_links(body, &cfg());
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target_path, "real.md");
    }

    #[test]
    fn skip_links_in_four_backtick_fence() {
        let body = "````\n```\n[not](fake.md)\n```\n````\n\n[real](real.md)";
        let edges = extract_links(body, &cfg());
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target_path, "real.md");
    }

    #[test]
    fn html_that_names_a_document_is_an_edge_where_the_tag_stands() {
        let body = "> <p align=center>\n> <a\n>   href=\"docs/a.md#top\">A</a>\n\n\
                    text <a href='b.md'>b</a> ![c](c.md)\n\n\
                    <!-- <a href=\"gone.md\"> -->\n\n`<a href=\"code.md\">` <img src=d.png>\n\n\
                    > see <a\n> href=e.md>e</a>\n";
        let found: Vec<(String, String)> = extract_links(body, &cfg())
            .into_iter()
            .map(|edge| (edge.target_path, edge.location.to_string()))
            .collect();
        let expected = [
            ("docs/a.md", "L3"),
            ("b.md", "L5"),
            ("c.md", "L5"),
            ("e.md", "L12"),
        ];
        assert_eq!(found, expected.map(|(a, b)| (a.to_string(), b.to_string())));
    }

    #[test]
    fn strip_anchor_fragment() {
        let body = "[link](docs/guide.md#section-3)";
        let edges = extract_links(body, &cfg());
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target_path, "docs/guide.md");
    }

    #[test]
    fn custom_import_pattern() {
        let body = "@import scripts/docs/parse.py\n\nSome text.";
        let edges = extract_links(
            body,
            &cfg_with_patterns(vec![LinkPattern {
                pattern: r"^@import\s+(.+?)\s*$".to_string(),
                relation: "imports".to_string(),
                code_spans: false,
            }]),
        );
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target_path, "scripts/docs/parse.py");
        assert_eq!(edges[0].relation, "imports");
    }

    #[test]
    fn custom_pattern_records_every_match_on_a_line() {
        // Every match on a line becomes an edge (not just the first) — so a
        // line referencing two files yields two edges, consistent with the
        // wikilink pass and the reference rewriter.
        let body = "@cite(a/one.md) and @cite(b/two.md)";
        let edges = extract_links(
            body,
            &cfg_with_patterns(vec![LinkPattern {
                pattern: r"@cite\(([^)]+)\)".to_string(),
                relation: "cites".to_string(),
                code_spans: false,
            }]),
        );
        let targets: Vec<&str> = edges.iter().map(|e| e.target_path.as_str()).collect();
        assert_eq!(targets, vec!["a/one.md", "b/two.md"]);
    }

    #[test]
    fn code_spans_pattern_binds_full_content_span_and_bare_prose() {
        // `` `adr-target` `` IS the citation under a `code_spans` pattern;
        // the same pattern still binds a bare prose mention.
        let body = "cite `adr-target` and bare adr-plain here";
        let edges = extract_links(
            body,
            &cfg_with_patterns(vec![LinkPattern {
                pattern: r"\b(adr-[a-z0-9-]+)\b".to_string(),
                relation: "references".to_string(),
                code_spans: true,
            }]),
        );
        let targets: Vec<&str> = edges.iter().map(|e| e.target_path.as_str()).collect();
        assert_eq!(targets, vec!["adr-target", "adr-plain"]);
    }

    #[test]
    fn code_spans_pattern_binds_a_span_its_whole_match_accounts_for() {
        // The citation idiom decorates the id, so the capture is not the
        // whole span — the pattern's match is, and that is what makes the
        // span a citation rather than sample code.
        let body = "see `@cite(adr-target)` here";
        let edges = extract_links(
            body,
            &cfg_with_patterns(vec![LinkPattern {
                pattern: r"@cite\(([^)]+)\)".to_string(),
                relation: "references".to_string(),
                code_spans: true,
            }]),
        );
        let targets: Vec<&str> = edges.iter().map(|e| e.target_path.as_str()).collect();
        assert_eq!(targets, vec!["adr-target"]);
    }

    #[test]
    fn code_spans_pattern_leaves_a_decorated_span_it_only_partly_explains() {
        // Same pattern, and the span holds more than the match accounts
        // for: what is left over is what makes it sample code.
        let body = "run `just @cite(adr-target)` now";
        let edges = extract_links(
            body,
            &cfg_with_patterns(vec![LinkPattern {
                pattern: r"@cite\(([^)]+)\)".to_string(),
                relation: "references".to_string(),
                code_spans: true,
            }]),
        );
        assert_eq!(edges.len(), 0);
    }

    #[test]
    fn a_body_opening_with_an_hrule_is_not_a_document_with_frontmatter() {
        // The split reads fence lines, not YAML, so a body whose first line
        // is `---` looks exactly like a document carrying frontmatter. Only
        // the caller knows which it holds: a constructor that guessed split
        // an already-split body a second time and hid the rest of it from
        // the builder alone, while the rewriter read the whole thing.
        let body = "---\ntext\n~~~\n---\ncite [[adr-old]]\n";
        let document = format!("---\nid: citer\n---\n{body}");
        let from_body = ProtectedSurfaces::of_body(body);
        let from_document = ProtectedSurfaces::of_document(&document);
        let offset = document.len() - body.len();
        assert_eq!(
            from_body.blocks,
            from_document
                .blocks
                .iter()
                .map(|&(s, e)| (s - offset, e - offset))
                .collect::<Vec<_>>(),
            "both readings see the same code, in the same places"
        );
        let cite = body.find("adr-old").expect("the citation");
        assert!(
            !from_body.in_prose(cite, cite + "adr-old".len()),
            "the fence is open, so the citation is inside code"
        );
    }

    #[test]
    fn code_spans_pattern_may_anchor_to_the_span_it_cites() {
        // The opt-in reads "a span whose entire content matches", so an
        // anchored pattern is the spelling it invites. It is only the
        // spelling that works when the pattern is matched against the
        // span's own text rather than against the line, whose first
        // character is a delimiter no citation pattern accounts for.
        let body = "cite `adr-target` here";
        let edges = extract_links(
            body,
            &cfg_with_patterns(vec![LinkPattern {
                pattern: r"^(adr-[a-z0-9-]+)$".to_string(),
                relation: "references".to_string(),
                code_spans: true,
            }]),
        );
        let targets: Vec<&str> = edges.iter().map(|e| e.target_path.as_str()).collect();
        assert_eq!(targets, vec!["adr-target"]);
    }

    #[test]
    fn code_spans_pattern_leaves_partial_span_match_as_code() {
        // The capture is only part of the span's content — `` `just
        // adr-tool` `` is sample code, not a citation.
        let body = "run `just adr-tool` now";
        let edges = extract_links(
            body,
            &cfg_with_patterns(vec![LinkPattern {
                pattern: r"\b(adr-[a-z0-9-]+)\b".to_string(),
                relation: "references".to_string(),
                code_spans: true,
            }]),
        );
        assert_eq!(edges.len(), 0);
    }

    #[test]
    fn a_fence_in_the_frontmatter_is_not_a_block_in_the_body() {
        // The document's markdown structure is not the body's: a fence
        // inside a YAML block scalar opens a code block that swallows
        // everything after it. Both readers of the verdict parse the body,
        // so a citation after such frontmatter is a citation to both — it
        // was one the builder bound and the rewriter refused, silently.
        let document = "---\nid: a\nnote: |\n  ```\n---\n\ncite `adr-target` here\n";
        let surfaces = ProtectedSurfaces::of_document(document);
        assert!(surfaces.blocks.is_empty(), "{:?}", surfaces.blocks);
        let re = regex::Regex::new(r"\b(adr-[a-z0-9-]+)\b").unwrap();
        let cited: Vec<&str> = surfaces
            .citations(document, &re)
            .into_iter()
            .map(|(s, e)| &document[s..e])
            .collect();
        assert_eq!(cited, ["adr-target"]);
    }

    #[test]
    fn code_spans_pattern_still_skips_code_blocks() {
        let body = "```\n`adr-fenced` and adr-bare\n```\n\ncite `adr-real`";
        let edges = extract_links(
            body,
            &cfg_with_patterns(vec![LinkPattern {
                pattern: r"\b(adr-[a-z0-9-]+)\b".to_string(),
                relation: "references".to_string(),
                code_spans: true,
            }]),
        );
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target_path, "adr-real");
    }

    #[test]
    fn span_content_stays_protected_without_code_spans_flag() {
        // Default policy unchanged: the span surface is opaque, only the
        // bare prose mention binds.
        let body = "cite `adr-target` and bare adr-plain here";
        let edges = extract_links(
            body,
            &cfg_with_patterns(vec![LinkPattern {
                pattern: r"\b(adr-[a-z0-9-]+)\b".to_string(),
                relation: "references".to_string(),
                code_spans: false,
            }]),
        );
        let targets: Vec<&str> = edges.iter().map(|e| e.target_path.as_str()).collect();
        assert_eq!(targets, vec!["adr-plain"]);
    }

    #[test]
    fn custom_pattern_skipped_in_code_block() {
        let body = "```\n@import not/real.py\n```\n\n@import real/file.py";
        let edges = extract_links(
            body,
            &cfg_with_patterns(vec![LinkPattern {
                pattern: r"^@import\s+(.+?)\s*$".to_string(),
                relation: "imports".to_string(),
                code_spans: false,
            }]),
        );
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target_path, "real/file.py");
    }

    #[test]
    fn a_leading_dot_slash_is_kept_because_it_says_which_frame() {
        // `./x` names the directory the document is in, to CommonMark and
        // to everything else that follows the link. Taken off here it
        // reaches the resolver as a path that could be read from the root
        // instead, and the graph binds a link nobody else opens there.
        let body = "[link](./relative/path.md)";
        let edges = extract_links(body, &cfg());
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target_path, "./relative/path.md");
    }

    /// A footnote's text is the document's, and a mark takes no link away.
    #[test]
    fn a_footnote_holds_links_and_hides_none() {
        let body = "Chosen for cost.[^1] [why[^2] not](a.md)\n\n[^1]: [ADR-1](b.md)\n\
                    [^2]: See [c](c.md).\n\n    And [d](d.md).\n\nLast.[^3]\n\n[^3]: e.md\n";
        let mut targets: Vec<String> = (extract_links(body, &cfg()).into_iter())
            .map(|edge| edge.target_path)
            .collect();
        targets.sort();
        assert_eq!(targets, ["a.md", "b.md", "c.md", "d.md", "e.md"]);
        let code = "Press ` once.\n[^1]: The ` key, see [B](b.md), or ` twice.\n";
        assert!(extract_links(code, &cfg()).is_empty(), "code to a rewrite");
    }

    #[test]
    fn skip_non_listed_extensions() {
        let body = "[img](picture.png)\n[doc](file.md)";
        let edges = extract_links(body, &cfg());
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target_path, "file.md");
    }

    #[test]
    fn additional_extensions_picked_up_from_config() {
        let body = "[a](one.md)\n[b](two.markdown)\n[c](three.txt)";
        let cfg = ParserConfig {
            extensions: vec![".md".into(), ".markdown".into()],
            ..ParserConfig::default()
        };
        let edges = extract_links(body, &cfg);
        let targets: Vec<&str> = edges.iter().map(|e| e.target_path.as_str()).collect();
        assert_eq!(targets, vec!["one.md", "two.markdown"]);
    }

    #[test]
    fn wikilinks_emit_references_when_enabled() {
        let body = "Refers to [[adr-001]] and [[guides/intro|see intro]].";
        let edges = extract_links(body, &cfg_with_wikilinks());
        let targets: Vec<&str> = edges.iter().map(|e| e.target_path.as_str()).collect();
        assert_eq!(targets, vec!["adr-001", "guides/intro"]);
        assert!(edges.iter().all(|e| e.relation == "references"));
    }

    #[test]
    fn wikilinks_off_by_default() {
        let body = "[[adr-001]]";
        let edges = extract_links(body, &cfg());
        assert!(edges.is_empty());
    }

    #[test]
    fn wikilinks_skipped_in_code_block() {
        let body = "```\n[[fake]]\n```\n\n[[real]]";
        let edges = extract_links(body, &cfg_with_wikilinks());
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target_path, "real");
    }

    #[test]
    fn wikilinks_skipped_in_inline_code_span() {
        // A wikilink inside an inline code span is sample text, not a
        // reference — the builder must not bind an edge the reference
        // rewriter (which protects inline code) would refuse to touch.
        let body = "use `[[fake]]` inline, but [[real]] is an edge";
        let edges = extract_links(body, &cfg_with_wikilinks());
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target_path, "real");
    }

    #[test]
    fn destinations_cover_inline_link_forms() {
        // Plain, titled, pointy, and fragment inline links yield the
        // destination span; a code-span link yields nothing. The
        // reference-style link's URL is surfaced from its definition
        // line (`[ref]: defn.md`), since that is where it lives.
        let content = "[a](one.md) [b](two.md \"t\") [c](<three.md>) [d](four.md#sec) \
                       `[e](code.md)` [f][ref]\n\n[ref]: defn.md\n";
        let got: Vec<&str> = Destination::in_document(content)
            .iter()
            .map(|d| &content[d.start..d.end])
            .collect();
        assert_eq!(
            got,
            vec!["one.md", "two.md", "three.md", "four.md#sec", "defn.md"]
        );
    }

    #[test]
    fn destinations_cover_reference_collapsed_shortcut() {
        // Reference, collapsed, and shortcut links all resolve through
        // their definition line — its URL is the single rewritable span.
        let content = "[full][r] and [coll][] and [short]\n\n[r]: one.md\n[coll]: two.md\n[short]: three.md\n";
        let mut got: Vec<&str> = Destination::in_document(content)
            .iter()
            .map(|d| &content[d.start..d.end])
            .collect();
        got.sort_unstable();
        assert_eq!(got, vec!["one.md", "three.md", "two.md"]);
    }

    #[test]
    fn destinations_match_labels_the_way_the_parser_does() {
        // CommonMark compares reference labels under Unicode case folding,
        // where `MASSE` and `maße` are one label. Folding them any other
        // way bound the edge for link extraction and surfaced nothing for
        // the rewriter, so the definition was left naming a moved file.
        let content = "[x][MASSE]\n\n[ma\u{df}e]: target.md\n";
        let destinations = Destination::in_document(content);
        let got: Vec<&str> = destinations.iter().map(|d| d.path.as_str()).collect();
        assert_eq!(got, vec!["target.md"]);
    }

    #[test]
    fn destinations_skip_unused_definition() {
        // A definition with no referencing link is not an edge in the
        // build, so the rewriter must leave it untouched.
        let content = "no links here\n\n[unused]: orphan.md\n";
        assert!(Destination::in_document(content).is_empty());
    }

    #[test]
    fn destinations_match_labels_case_and_whitespace_insensitively() {
        // CommonMark compares reference labels case- and
        // whitespace-insensitively. The builder binds `[x][REF]` to
        // `[ref]: target.md`, so the rewriter must surface that
        // definition's span despite the casing / spacing mismatch —
        // otherwise rename would dangle the edge.
        for content in [
            "[x][REF]\n\n[ref]: target.md\n",
            "[x][My  Ref]\n\n[my ref]: target.md\n",
        ] {
            let got: Vec<&str> = Destination::in_document(content)
                .iter()
                .map(|d| &content[d.start..d.end])
                .collect();
            assert_eq!(got, vec!["target.md"], "content: {content:?}");
        }
    }

    #[test]
    fn a_destination_names_the_path_its_spelling_encodes() {
        // Entity and backslash escapes are part of the destination
        // grammar, so `old&#x2e;md` and `a\(1\).md` name `old.md` and
        // `a(1).md` — the strings the builder binds as edge targets. The
        // span stays the bytes that spelled them, which is what a rewrite
        // has to replace.
        let content = "[a](old&#x2e;md) [b](a\\(1\\).md) [c](plain.md#sec)\n";
        let destinations = Destination::in_document(content);
        let got: Vec<(&str, &str, &str)> = destinations
            .iter()
            .map(|d| (&content[d.start..d.end], d.path.as_str(), d.suffix.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("old&#x2e;md", "old.md", ""),
                ("a\\(1\\).md", "a(1).md", ""),
                ("plain.md#sec", "plain.md", "#sec"),
            ]
        );
    }

    #[test]
    fn an_escaped_delimiter_does_not_end_the_span_it_is_inside() {
        // `\>` inside pointy brackets and `\]` inside a reference label
        // are the destination grammar's own escapes. Cut on the raw byte,
        // the span held a fragment of a destination whose decoded path the
        // builder had bound — and a pointy spelling is what this crate
        // writes for a path carrying `>`, so it could not read its own
        // output back.
        for (content, span, path) in [
            ("[x](<a\\>b.md>)\n", "a\\>b.md", "a>b.md"),
            ("[q][a\\]b]\n\n[a\\]b]: x.md\n", "x.md", "x.md"),
        ] {
            let destinations = Destination::in_document(content);
            let got: Vec<(&str, &str)> = destinations
                .iter()
                .map(|d| (&content[d.start..d.end], d.path.as_str()))
                .collect();
            assert_eq!(got, vec![(span, path)], "content: {content:?}");
        }
    }

    #[test]
    fn a_link_inside_a_link_label_does_not_take_the_outer_link_slot() {
        // A label can hold a link: an autolink opens one, and pulldown
        // still parses the outer link around it. Sharing one slot, the
        // inner `End` consumed the outer link's, so the builder bound an
        // edge whose destination the rewriter never saw.
        for (content, expected) in [
            ("[see <http://x> here](a.md)\n", vec!["a.md"]),
            ("[mail <a@b.com> me](a.md)\n", vec!["a.md"]),
            ("[img ![alt](i.png) here](a.md)\n", vec!["a.md", "i.png"]),
            (
                "[![](i.png)](a.md) [](b.md)\n",
                vec!["a.md", "i.png", "b.md"],
            ),
            (
                "[![alt][i] <img src=j.png>](a.md)\n\n[i]: i.png\n",
                vec!["a.md", "i.png", "j.png"],
            ),
        ] {
            let destinations = Destination::in_document(content);
            let got: Vec<&str> = destinations
                .iter()
                .map(|d| &content[d.start..d.end])
                .collect();
            assert_eq!(got, expected, "content: {content:?}");
        }
    }

    #[test]
    fn an_autolink_names_a_uri_so_it_is_not_an_edge() {
        // `<foo:old.md>` is an autolink by the grammar that admits it —
        // CommonMark requires the scheme — and it carries no destination
        // to rewrite, only its own text. Bound as an edge it was one no
        // rename could follow.
        let cfg = ParserConfig {
            extensions: vec![".md".into()],
            ..ParserConfig::default()
        };
        let edges = extract_links("uri <foo:old.md> mail <a@b.md> inline [x](a@b.md)\n", &cfg);
        let targets: Vec<&str> = edges.iter().map(|e| e.target_path.as_str()).collect();
        assert_eq!(targets, vec!["a@b.md"]);
    }

    #[test]
    fn a_destination_outside_the_project_names_no_path() {
        // The one reading of a destination is shared with link
        // extraction, so what `process_link_target` refuses to bind the
        // rewriter never offers to repoint.
        let content = "[a](https://example.com/x.md) [b](mailto:a@b.md) [c](#frag)\n";
        assert!(Destination::in_document(content).is_empty());
    }

    #[test]
    fn extract_links_requires_extension_on_markdown_targets() {
        // A standard markdown link is an edge only when its target
        // carries a configured extension — `[x](docs/old)` is not an
        // edge, mirroring the guard the reference rewriter applies so
        // the two never disagree on extensionless markdown links.
        let cfg = ParserConfig {
            extensions: vec![".md".into()],
            ..ParserConfig::default()
        };
        let edges = extract_links("bare [x](docs/old) and full [y](docs/old.md)", &cfg);
        let targets: Vec<&str> = edges.iter().map(|e| e.target_path.as_str()).collect();
        assert_eq!(targets, vec!["docs/old.md"]);
    }

    #[test]
    fn line_offsets_sentinel() {
        let offsets = compute_line_offsets("a\nbb\n\nccc");
        assert_eq!(offsets, vec![0, 2, 5, 6]);
        assert_eq!(line_for_offset(&offsets, 0), 1);
        assert_eq!(line_for_offset(&offsets, 2), 2);
        assert_eq!(line_for_offset(&offsets, 7), 4);
    }

    // ─── extract_structure / parse_heading ──────────────────────────────
}
