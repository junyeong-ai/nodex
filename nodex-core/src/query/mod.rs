pub mod dependents;
pub mod detect;
pub mod issues;
pub mod listing;
pub mod recent;
pub mod search;
pub mod similar;
pub mod structure;
pub mod traverse;

use jiff::civil::Date;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::config::BUILTIN_FRONTMATTER_FIELDS;
use crate::model::Node;

/// Common identifying view of a node embedded in every query result.
/// Flattened by serde so the JSON shape is `{ id, title, kind, status,
/// path, ...query-specific fields }` — uniform across every query.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct NodeRef {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub status: String,
    pub path: String,
}

impl NodeRef {
    pub fn from_node(node: &Node) -> Self {
        Self {
            id: node.id.clone(),
            title: node.title.clone(),
            kind: node.kind.to_string(),
            status: node.status.to_string(),
            path: crate::path_guard::forward_string(&node.path),
        }
    }
}

/// `text` as a query compares it: without case, and composed (NFC), since the
/// two Unicode forms of a word look the same wherever one is copied from.
fn folded(text: &str) -> String {
    match crate::path_guard::composed(text) {
        Some(composed) => composed.to_lowercase(),
        None => text.to_lowercase(),
    }
}

/// The five [`NodeRef`] field names, the vocabulary `--fields`
/// projection accepts. Kept next to the struct so the two cannot
/// drift.
pub const NODE_REF_FIELDS: &[&str] = &["id", "title", "kind", "status", "path"];

/// Ranked candidates and the count excluded because the target carries no weighted signal.
#[derive(Debug, Clone)]
pub struct RankingOutcome<T> {
    pub entries: Vec<T>,
    pub unscored: usize,
}

/// A detector's findings and the population it guards. `subjects` is
/// what the detector's exemptions left it standing over, never the
/// offending subset — so `entries: []` over `subjects: 0` is a corpus
/// nothing measures, which an empty list alone cannot say, and the
/// count means the same thing here as it does in
/// [`crate::rules::RuleRun::subjects`].
///
/// Both leave one pass, because a detection predicate is read by a rule
/// and by a listing at once: the rule reports `subjects` as its reach
/// and `entries` as its violations, so a reach that disagreed with the
/// findings is not expressible.
#[derive(Debug, Clone)]
pub struct DetectionOutcome<T> {
    pub entries: Vec<T>,
    pub subjects: usize,
    pub unjudged: usize,
}

impl<T> DetectionOutcome<T> {
    /// A detector standing over nothing: no population, so no findings — what a
    /// declared threshold no document can be placed against leaves behind. A
    /// threshold the project does not declare is a different state:
    /// [`crate::query::detect::find_stale`] answers `None` there.
    pub fn inert() -> Self {
        Self {
            entries: Vec::new(),
            subjects: 0,
            unjudged: 0,
        }
    }
}

/// Field-projected view of [`NodeRef`] for `query nodes --fields` —
/// the token-economy surface: an agent that only needs ids does not
/// pay for titles and paths. A sibling shape rather than an
/// `Option`-ised [`NodeRef`] on purpose: `NodeRef` is flattened into
/// every other list entry, and its five fields are non-null there by
/// contract — typed codegen clients must keep that guarantee.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct NodeRefProjection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

impl NodeRefProjection {
    /// Project `node_ref` onto exactly `fields` — a name absent from
    /// `fields` is dropped (its `Option` is `None`, omitted by
    /// `skip_serializing_if`). An empty `fields` keeps no spine field at
    /// all; the default `query nodes` listing (no `--fields`) passes the
    /// full [`NODE_REF_FIELDS`] set explicitly, so it always emits the
    /// five-field identity and never a bare object. Unknown names are the
    /// caller's responsibility to reject up-front (the CLI validates
    /// against the spine ∪ declared fields); this constructor only keeps
    /// or drops.
    pub fn from_node_ref(node_ref: NodeRef, fields: &[String]) -> Self {
        let keep = |name: &str| fields.iter().any(|f| f == name);
        Self {
            id: keep("id").then_some(node_ref.id),
            title: keep("title").then_some(node_ref.title),
            kind: keep("kind").then_some(node_ref.kind),
            status: keep("status").then_some(node_ref.status),
            path: keep("path").then_some(node_ref.path),
        }
    }
}

/// A `query nodes` listing entry: the projected [`NodeRef`] spine plus
/// any requested non-spine frontmatter fields (other built-ins like
/// `owner` / `created` / `tags`, and project-declared `attrs` keys)
/// under `attrs`. The spine stays top-level so the five identity fields
/// keep their non-null contract for typed clients; enrichment lands in
/// a nested map so a project-declared key can never collide with an
/// entry's structural fields. `attrs` is omitted when empty (no
/// non-spine field was requested), so the default `query nodes` shape is
/// byte-identical to the bare spine.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct NodeListingEntry {
    #[serde(flatten)]
    pub node: NodeRefProjection,
    // `default + skip_serializing_if = empty` (the convention `Node` uses): an entry without a declared
    // non-spine field projected omits `attrs` entirely, and the schema
    // marks it optional so a default listing validates.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attrs: BTreeMap<String, serde_json::Value>,
}

impl NodeListingEntry {
    /// Project a node onto a listing entry: `spine_fields` selects which
    /// of the five identity fields appear (empty = none), `extra_fields`
    /// names non-spine frontmatter fields to enrich `attrs` (empty =
    /// none). Vocabularies are validated by the CLI before this is reached.
    ///
    /// Today this is the seam behind `query nodes --fields` only — the one
    /// caller is `find_nodes_projected`. The other NodeRef-bearing
    /// listings (`search`, `backlinks`, `orphans`, `stale`, `chain`,
    /// `covered-by`) flatten the full [`NodeRef`] and always emit the
    /// five-field spine; none accepts `--fields`. Were projection extended
    /// to them, the long-term shape is a CLI-layer projector that drops
    /// fields at serialization for opted-in listings — *not* swapping
    /// [`NodeRef`] for [`NodeRefProjection`] inside the shared entry
    /// types, which are double-duty (a JSON contract *and* in-process data
    /// read as non-`Option` by `output/markdown.rs` and embedded in
    /// [`crate::query::issues::IssueReport`]) and each carry per-entry
    /// fields beyond the spine.
    pub fn project(node: &Node, spine_fields: &[String], extra_fields: &[String]) -> Self {
        Self {
            node: NodeRefProjection::from_node_ref(NodeRef::from_node(node), spine_fields),
            attrs: if extra_fields.is_empty() {
                BTreeMap::new()
            } else {
                collect_frontmatter(node, extra_fields)
            },
        }
    }
}

/// Read the requested frontmatter fields off a node.
///
/// Built-in fields are looked up against the canonical serde
/// projection of [`Node`] itself, so the field vocabulary stays
/// single-sourced through [`BUILTIN_FRONTMATTER_FIELDS`] and any
/// future built-in addition (struct field + const entry) is surfaced
/// automatically — no parallel match arm to maintain. Project-declared
/// fields are drawn from [`Node::attrs`], the canonical catch-all for
/// any frontmatter key not built in.
///
/// Fields the source node does not carry (a built-in `Option::None`,
/// an empty `Vec`, or a missing `attrs` key) are omitted entirely
/// rather than surfaced as JSON `null` — matching the
/// `skip_serializing_if` convention already used elsewhere in the
/// envelope.
pub(crate) fn collect_frontmatter(
    node: &Node,
    fields: &[String],
) -> BTreeMap<String, serde_json::Value> {
    let node_json =
        serde_json::to_value(node).expect("Node is always JSON-serialisable by construction");
    let mut out = BTreeMap::new();
    for field in fields {
        if BUILTIN_FRONTMATTER_FIELDS.contains(&field.as_str()) {
            // Built-in: top-level key on Node's serde projection. If
            // the field was omitted by `skip_serializing_if`, it's
            // absent from the JSON — propagate that absence.
            if let Some(v) = node_json.get(field) {
                out.insert(field.clone(), v.clone());
            }
        } else if let Some(values) = node.frontmatter_relations.get(field) {
            out.insert(field.clone(), serde_json::json!(values));
        } else if let Some(v) = node.attrs.get(field) {
            // Project-declared: lives under the `attrs` catch-all.
            out.insert(field.clone(), v.clone());
        }
    }
    out
}

/// The canonical body of `node`, read again from the file it was graphed from.
pub fn read_body(root: &std::path::Path, node: &Node) -> crate::Result<String> {
    let path = root.join(&node.path);
    let content = std::fs::read_to_string(&path).map_err(|source| crate::Error::Io {
        path: path.clone(),
        source,
    })?;
    let text = node.canonical_text(&content)?;
    let (_, body) = crate::parser::frontmatter::split_frontmatter(&text)
        .map_err(|source| crate::Error::Parse { path, source })?;
    Ok(body.to_string())
}

/// Whole days from `date` to `today`. Clamps negatives (future dates
/// from clock skew or post-dating) to 0 and saturates at `u32::MAX`,
/// so every "days ago" / "days since" surface computes the same value
/// the same way.
pub(crate) fn days_between_clamped(today: Date, date: Date) -> u32 {
    u32::try_from((today - date).get_days()).unwrap_or(0)
}

/// A list answer, in the query's deterministic order.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Listing<T> {
    pub items: Vec<T>,
    /// Every match, whether or not `items` holds it.
    pub total: usize,
    /// How many `items` holds; absent when that is every match.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub returned: Option<usize>,
}

impl<T> Listing<T> {
    pub fn new(items: Vec<T>) -> Self {
        Self::capped(items, None)
    }

    /// Keeps the first `limit` of `items`. No list is cut anywhere else, so
    /// none is short without saying so.
    pub fn capped(mut items: Vec<T>, limit: Option<usize>) -> Self {
        let total = items.len();
        if let Some(limit) = limit {
            items.truncate(limit);
        }
        Self {
            returned: (items.len() < total).then_some(items.len()),
            total,
            items,
        }
    }
}

/// A listing of the documents a judgment found, with how many it judged.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DetectionListing<T> {
    #[serde(flatten)]
    pub listing: Listing<T>,
    /// The documents judged.
    pub subjects: usize,
    /// The documents asked about that lack the date they are judged by.
    pub unjudged: usize,
}
