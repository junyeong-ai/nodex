use jiff::civil::Date;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::kind::Kind;
use super::status::Status;

/// One parser-owned frontmatter field whose authored value failed its type
/// coercion (bad date, bad bool, non-string scalar, malformed list).
/// Recorded on the node at parse time — the field reads as absent
/// everywhere downstream (absence semantics, nothing fabricated) — so
/// the `field_parse` check rule stays a pure function of
/// `(graph, config)`. `found` is the YAML value's type name, plus the
/// rendered scalar (truncated) for scalar values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FieldParseIssue {
    pub field: String,
    pub expected: String,
    pub found: String,
}

/// A document node in the graph.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Node {
    // === Identity ===
    pub id: String,
    #[serde(
        serialize_with = "serialize_path_forward",
        deserialize_with = "deserialize_path"
    )]
    #[schemars(with = "String")]
    pub path: PathBuf,
    pub title: String,
    pub kind: Kind,

    // === Lifecycle ===
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::calendar::DaySchema>")]
    pub created: Option<Date>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::calendar::DaySchema>")]
    pub updated: Option<Date>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::calendar::DaySchema>")]
    pub reviewed: Option<Date>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,

    // === Relations (from frontmatter) ===
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supersedes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub implements: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Source-code (or other out-of-graph) paths this document covers.
    /// Each entry becomes an outgoing edge with relation `"covers"`. A code
    /// path sits outside the doc graph, so its target stays
    /// [`crate::model::ResolvedTarget::Unresolved`]; a path naming a document
    /// resolves to it.
    /// Consumed by `GitDriftRule` (drift signal against covered code)
    /// and `nodex query covered-by` (reverse lookup).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub covers: Vec<String>,

    // === Flags ===
    #[serde(default)]
    pub orphan_ok: bool,

    // === Extension point for project-specific frontmatter fields ===
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attrs: BTreeMap<String, serde_json::Value>,
    /// Normalized project-declared ID relations, keyed by authored field.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub frontmatter_relations: BTreeMap<String, Vec<String>>,

    // === Body fingerprints (parser-computed; never authored) ===
    //
    // `body_hash` and `body_lines_hash` are the
    // structural fingerprint of the document body, computed once at parse
    // time and stored on the node so check-time rules stay pure functions
    // of `(graph, config)`. They drive [`crate::rules::body_immutable`]:
    // the `frozen` mode compares `body_hash`; the `append_only` mode
    // compares `body_lines_hash` for prefix equality. The hashes are SHA-256 hex digests via [`crate::hash::sha256_hex`] — same
    // algorithm the build cache uses, so swapping is a single-file edit.
    /// SHA-256 hex of the body text after frontmatter splitting,
    /// `""` for a body-less document.
    #[serde(default)]
    pub body_hash: String,
    /// Per-line SHA-256 hex of every body line (in order, frontmatter
    /// excluded). Vec length equals the number of `body.lines()`
    /// elements; collapse-detection (`append_only`) compares this
    /// vector for prefix equality. Empty for a body-less document.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub body_lines_hash: Vec<String>,
    /// The file line the body's first line is on: 1 without frontmatter,
    /// the line after the closing fence otherwise. Every line the graph
    /// reports counts from the top of the file; this is where the body's
    /// own line count starts among them.
    pub body_start_line: usize,
    /// SHA-256 hex of the exact bytes the parse consumed
    /// (pre-canonicalisation) — the digest the build cache keys on.
    #[serde(default)]
    pub content_hash: String,

    // === Parse diagnostics (parser-computed; never authored) ===
    /// Parser-owned frontmatter fields whose authored value failed coercion.
    /// Each entry reads as an absent field downstream and produces one
    /// Error-severity `field_parse` violation in `check`. Sorted by
    /// field name for deterministic output.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parse_issues: Vec<FieldParseIssue>,
    /// Inferrable built-in fields (`id` / `title` / `kind` / `status`)
    /// the document did **not** author with a non-empty value — their
    /// value came from a fallback (identity rule, H1/stem title,
    /// `statuses.initial`), not from frontmatter. An empty authored
    /// string counts as not-authored here, matching the resolver, which
    /// infers an empty `id`/`kind`/`status` all the same. Captured once
    /// at parse, before inference fills the resolved value, so a
    /// check-time rule can tell "inferred" from "authored" without
    /// re-reading the file. A field authored but malformed is **excluded**
    /// (it carries a `parse_issue` instead, which `field_parse` reds) — so
    /// this never claims a value the author wrote was "not authored".
    /// Drives the opt-in `schema.require_explicit` rule. Sorted for
    /// deterministic output.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inferred_fields: Vec<String>,
}

impl Node {
    pub fn relation_values(&self, field: &str) -> Option<&[String]> {
        match field {
            "supersedes" => Some(&self.supersedes),
            "implements" => Some(&self.implements),
            "related" => Some(&self.related),
            _ => self.frontmatter_relations.get(field).map(Vec::as_slice),
        }
    }

    /// Whether these exact file bytes are the revision represented by this node.
    pub fn matches_content(&self, content: &str) -> bool {
        self.content_hash == crate::hash::sha256_hex(content)
    }

    /// `content` as the parser reads it, once it is known to be the revision
    /// this node was graphed from.
    pub(crate) fn canonical_text(&self, content: &str) -> crate::Result<String> {
        if !self.matches_content(content) {
            return Err(crate::Error::WriteConflict(self.path.clone()));
        }
        Ok(crate::parser::frontmatter::canonicalize(content).into_owned())
    }

    /// True when this node's kind passes a config `kinds` filter: empty
    /// means no restriction, otherwise the kind must be listed. A lock block
    /// is read through `rules::lock_holds` instead, which takes the kind of
    /// the frame its caller judges in.
    #[inline]
    pub fn matches_kinds(&self, kinds: &[String]) -> bool {
        super::kind_allowed(kinds, self.kind.as_str())
    }
}

/// Validate an explicitly supplied node id at a write seam.
///
/// Inferred ids are slugs by construction; an explicit id is free-form,
/// but it must round-trip through every reference syntax nodex itself
/// writes: a body `[[wikilink]]` capture is trimmed on parse, and `[`,
/// `]`, `|`, and line breaks are wikilink / reference metacharacters.
/// An id that is not trim-stable — or empty, or carrying those
/// metacharacters — would be written by `scaffold` or repointed by
/// `retarget` into a reference the next build cannot resolve back to
/// the node: the tool would manufacture a dangling reference. Refuse at
/// the seam instead. Unicode ids remain fully legal.
pub fn validate_explicit_id(id: &str) -> crate::error::Result<()> {
    let trim_stable = id.trim() == id;
    let has_metachar = id
        .chars()
        .any(|c| matches!(c, '[' | ']' | '|' | '`' | '\n' | '\r'));
    if id.is_empty() || !trim_stable || has_metachar {
        return Err(crate::error::Error::InvalidArgument(format!(
            "node id {id:?} is not reference-safe: an id must be non-empty, without \
             leading/trailing whitespace, and free of the reference metacharacters \
             `[`, `]`, `|`, `` ` ``, and line breaks — references nodex writes for it \
             could not resolve back to the node"
        )));
    }
    Ok(())
}

/// Serialize a path with forward slashes so JSON output is stable
/// across Windows and Unix. Shared across modules that serialise
/// `PathBuf` fields to JSON.
pub fn serialize_path_forward<S: serde::Serializer>(path: &Path, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&crate::path_guard::forward_string(path))
}

/// Deserialize a path from a JSON string.
pub fn deserialize_path<'de, D: serde::Deserializer<'de>>(d: D) -> Result<PathBuf, D::Error> {
    let s = String::deserialize(d)?;
    Ok(PathBuf::from(s))
}

/// Document metadata for readers, independent of graph fingerprints.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct NodeMetadata {
    // === Identity ===
    pub id: String,
    #[serde(
        serialize_with = "serialize_path_forward",
        deserialize_with = "deserialize_path"
    )]
    #[schemars(with = "String")]
    pub path: PathBuf,
    pub title: String,
    pub kind: Kind,

    // === Lifecycle ===
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::calendar::DaySchema>")]
    pub created: Option<Date>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::calendar::DaySchema>")]
    pub updated: Option<Date>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<crate::calendar::DaySchema>")]
    pub reviewed: Option<Date>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,

    // === Relations (from frontmatter) ===
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supersedes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub implements: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Source-code (or other out-of-graph) paths this document covers.
    /// Each entry becomes an outgoing edge with relation `"covers"`. A code
    /// path sits outside the doc graph, so its target stays
    /// [`crate::model::ResolvedTarget::Unresolved`]; a path naming a document
    /// resolves to it.
    /// Consumed by `GitDriftRule` (drift signal against covered code)
    /// and `nodex query covered-by` (reverse lookup).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub covers: Vec<String>,

    // === Flags ===
    #[serde(default)]
    pub orphan_ok: bool,

    // === Extension point for project-specific frontmatter fields ===
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attrs: BTreeMap<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub frontmatter_relations: BTreeMap<String, Vec<String>>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parse_issues: Vec<FieldParseIssue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inferred_fields: Vec<String>,
}

impl From<&Node> for NodeMetadata {
    fn from(node: &Node) -> Self {
        let Node {
            id,
            path,
            title,
            kind,
            status,
            created,
            updated,
            reviewed,
            owner,
            supersedes,
            superseded_by,
            implements,
            related,
            tags,
            covers,
            orphan_ok,
            attrs,
            frontmatter_relations,
            parse_issues,
            inferred_fields,
            body_hash: _,
            body_lines_hash: _,
            body_start_line: _,
            content_hash: _,
        } = node;
        Self {
            id: id.clone(),
            path: path.clone(),
            title: title.clone(),
            kind: kind.clone(),
            status: status.clone(),
            created: *created,
            updated: *updated,
            reviewed: *reviewed,
            owner: owner.clone(),
            supersedes: supersedes.clone(),
            superseded_by: superseded_by.clone(),
            implements: implements.clone(),
            related: related.clone(),
            tags: tags.clone(),
            covers: covers.clone(),
            orphan_ok: *orphan_ok,
            attrs: attrs.clone(),
            frontmatter_relations: frontmatter_relations.clone(),
            parse_issues: parse_issues.clone(),
            inferred_fields: inferred_fields.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn node_with_kind(k: &str) -> Node {
        Node {
            id: "x".into(),
            path: PathBuf::from("x.md"),
            title: "x".into(),
            kind: Kind::new(k),
            status: Status::new("active"),
            created: None,
            updated: None,
            reviewed: None,
            owner: None,
            supersedes: vec![],
            superseded_by: None,
            implements: vec![],
            related: vec![],
            tags: vec![],
            covers: vec![],
            orphan_ok: false,
            attrs: BTreeMap::new(),
            frontmatter_relations: Default::default(),
            body_hash: String::new(),
            body_lines_hash: Vec::new(),
            body_start_line: 1,
            content_hash: String::new(),
            parse_issues: vec![],
            inferred_fields: vec![],
        }
    }

    #[test]
    fn matches_kinds_empty_list_passes_every_node() {
        // The identity predicate: an empty filter means "no
        // restriction on kind" — every node passes regardless of
        // what `kind` it carries. This is the recommended default
        // while a project is still deciding which kinds to lock down.
        assert!(node_with_kind("anything").matches_kinds(&[]));
    }

    #[test]
    fn matches_kinds_populated_list_is_or_within() {
        // OR-within-category semantics: a node matches when its kind
        // appears in *any* of the listed kinds. A node whose kind is
        // absent is rejected — same convention `NodeFilter` uses, so
        // authors moving between query filters and rule kind lists
        // never relearn the rule.
        let allowed = vec!["spec".into(), "adr".into()];
        assert!(node_with_kind("spec").matches_kinds(&allowed));
        assert!(node_with_kind("adr").matches_kinds(&allowed));
        assert!(!node_with_kind("readme").matches_kinds(&allowed));
    }

    #[test]
    fn explicit_ids_must_be_reference_safe() {
        // Reference-safe ids round-trip through every syntax nodex
        // writes; everything else is refused at the write seams.
        for ok in ["adr-001", "유니코드-아이디", "emoji-😀", "a", "x_y.z"] {
            assert!(validate_explicit_id(ok).is_ok(), "{ok:?} must be legal");
        }
        for bad in [
            "",
            " padded",
            "padded ",
            " both ",
            "tab\t",
            "with]bracket",
            "with[bracket",
            "pipe|sep",
            "line\nbreak",
            "cr\rbreak",
            "back`tick",
        ] {
            assert!(
                validate_explicit_id(bad).is_err(),
                "{bad:?} must be refused"
            );
        }
    }
}
