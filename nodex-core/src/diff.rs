//! Structural diff between two graph snapshots.
//!
//! Pure transformation of two [`Graph`] values into a [`GraphDiff`]
//! describing every node addition / removal, edge addition / removal,
//! status transition, frontmatter field change, and move. No policy, no
//! heuristics — downstream callers (rule policies, CI gates, the CLI's
//! human-readable report) decide what to do with the delta.

use schemars::JsonSchema;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::model::{Edge, Graph, Node, ResolvedTarget, UnresolvedCause};
use crate::query::NodeRef;

/// A structural delta between graph A (the "before" snapshot) and
/// graph B (the "after" snapshot).
#[derive(Debug, Clone, Default, Serialize, JsonSchema)]
pub struct GraphDiff {
    pub added_nodes: Vec<NodeRef>,
    pub removed_nodes: Vec<NodeRef>,
    pub added_edges: Vec<EdgeRef>,
    pub removed_edges: Vec<EdgeRef>,
    pub status_transitions: Vec<StatusTransition>,
    pub field_changes: Vec<FieldChange>,
    /// Documents present in both snapshots under a different path — a
    /// move that kept the record's id. Nothing authored changed, and
    /// every path-keyed reading of the document did: which rules'
    /// globs select it, what its filename must match, how a relative
    /// reference from it resolves.
    pub path_changes: Vec<PathChange>,
    /// Per-node body-text deltas — one entry whenever the body
    /// fingerprint changed between `before` and `after`. Powers
    /// [`crate::rules::body_immutable`]: the rule consumes this slice
    /// instead of re-reading files. New / removed nodes never appear
    /// here (those are captured by `added_nodes` / `removed_nodes`);
    /// only ids present in both snapshots produce a [`BodyChange`].
    pub body_changes: Vec<BodyChange>,
    /// The documents whose own text names something it did not, or no longer
    /// does: written differently, or reaching a document that came or went.
    #[serde(skip)]
    pub referrers: BTreeSet<String>,
    /// The documents such a text names now or named before.
    #[serde(skip)]
    pub relinked: BTreeSet<String>,
}

/// A flat view of an [`Edge`] suitable for diff output. We re-emit the
/// target shape verbatim so downstream readers see exactly the same
/// `{ type, id }` / `{ type, raw, cause }` shape as in `graph.json`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EdgeRef {
    pub source: String,
    pub target: ResolvedTarget,
    pub relation: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct StatusTransition {
    pub id: String,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct PathChange {
    pub id: String,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct FieldChange {
    pub id: String,
    /// Frontmatter field name. Owned `String` rather than `&'static str`
    /// so dynamic `attrs` keys are first-class — the diff primitive must
    /// be safe for library callers that invoke it repeatedly in a
    /// long-running process.
    pub field: String,
    /// `None` when the field was unset in the "before" snapshot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<serde_json::Value>,
    /// `None` when the field was unset in the "after" snapshot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<serde_json::Value>,
}

/// One per-node body delta — emitted only when the body fingerprint
/// changed between the "before" and "after" snapshots. Carries the
/// whole-body hash (so `frozen`-mode rules just compare two strings),
/// the per-line hash vectors (so `append_only`-mode rules can decide
/// prefix-equality without re-reading files), and the body structure
/// (so a section-confined `append_only` rule can place what was appended
/// and see what it resolves).
///
/// Storing the hash vectors rather than the body text is the
/// principled trade-off: rules stay pure functions of
/// `(graph, config)`, and a corpus of 10k docs with 100 lines each
/// costs ~3 MB of fingerprint data — acceptable for the immutability
/// guarantees it underwrites.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct BodyChange {
    /// The document whose text changed; `git diff` shows how.
    pub id: String,
    #[serde(skip)]
    pub before_hash: String,
    #[serde(skip)]
    pub after_hash: String,
    #[serde(skip)]
    pub before_lines_hash: Vec<String>,
    #[serde(skip)]
    pub after_lines_hash: Vec<String>,
}

impl GraphDiff {
    /// The ids the "before" snapshot did not hold.
    ///
    /// Every per-node channel a diff carries — [`Self::status_transitions`],
    /// [`Self::field_changes`], [`Self::path_changes`], [`Self::body_changes`]
    /// — is built over the ids
    /// the two snapshots share, so not one of them can ever name one of these.
    /// A rule judging a record against its prior state therefore has no prior
    /// state to judge and no channel that could reach it, which is why the
    /// population such a rule reports guarding leaves them out: a reach the
    /// verdict can never match is worse than no reach at all.
    ///
    /// It is the precondition [`Self::before_status`] and [`Self::before_kind`]
    /// are written under. Both answer for a still-present node and fall back to
    /// the value they are handed, so asked about one of these ids they describe
    /// the document as it stands rather than as the baseline held it — which
    /// reads as a record the baseline governed when no baseline record exists.
    pub fn added_ids(&self) -> BTreeSet<&str> {
        self.added_nodes.iter().map(|n| n.id.as_str()).collect()
    }

    /// The status a still-present node held in the "before" snapshot.
    ///
    /// Derived from the transition stream: a status change is a
    /// [`StatusTransition`] whose `from` is the prior status; absent a
    /// transition the status was unchanged, so `current` (the after
    /// status) is also the prior one. Lets a diff-aware rule reason about
    /// "what was true before this edit" — e.g. immutability that applies
    /// only to a doc that was *already* terminal, so the very write that
    /// first makes it terminal is not retroactively rejected.
    pub fn before_status<'a>(&'a self, id: &str, current: &'a str) -> &'a str {
        self.status_transitions
            .iter()
            .find(|t| t.id == id)
            .map_or(current, |t| t.from.as_str())
    }

    /// The kind a still-present node held in the "before" snapshot.
    /// `kind` is a tracked frontmatter field, so a kind change surfaces as
    /// a [`FieldChange`]; absent one the kind was unchanged and `current`
    /// is also the prior kind. Lets kind-scoped rules gate on the kind the
    /// node had *before* the edit, not after.
    pub fn before_kind<'a>(&'a self, id: &str, current: &'a str) -> &'a str {
        self.field_changes
            .iter()
            .find(|c| c.id == id && c.field == "kind")
            .and_then(|c| c.before.as_ref())
            .and_then(serde_json::Value::as_str)
            .unwrap_or(current)
    }

    /// The documents whose own record differs between the snapshots: present
    /// in one alone, or with another status, field, path or body.
    pub fn changed_ids(&self) -> BTreeSet<&str> {
        let mut ids = BTreeSet::new();
        ids.extend(self.added_nodes.iter().map(|n| n.id.as_str()));
        ids.extend(self.removed_nodes.iter().map(|n| n.id.as_str()));
        ids.extend(self.status_transitions.iter().map(|t| t.id.as_str()));
        ids.extend(self.field_changes.iter().map(|c| c.id.as_str()));
        ids.extend(self.path_changes.iter().map(|c| c.id.as_str()));
        ids.extend(self.body_changes.iter().map(|c| c.id.as_str()));
        ids
    }

    /// The membership view of this diff, computed once for a pass that
    /// asks it per finding. `since` is the ref the diff was taken
    /// against, and `gone` the files it held that the project does not.
    pub fn touched(&self, since: &str, gone: &BTreeSet<String>) -> Touched {
        Touched {
            documents: self
                .changed_ids()
                .into_iter()
                .map(str::to_string)
                .chain(self.referrers.iter().cloned())
                .collect(),
            relinked: self.relinked.clone(),
            gone: gone.clone(),
            since: since.to_string(),
        }
    }
}

/// What a diff touched, as two membership questions and the range it
/// arrived in. A finding is about a document, and a diff reaches a
/// document two ways: through its own record, or through another's text
/// naming it. Which of the two a rule's
/// findings answer to is the rule's to say
/// ([`crate::rules::Rule::touched_by`]) — the diff cannot know whether
/// a rule reads a document or its neighbours. A rule whose reading is
/// git's rather than the graph's asks git about [`Self::since`]`..HEAD`
/// instead, because a graph diff carries no record for a path outside
/// the graph.
#[derive(Debug, Clone)]
pub struct Touched {
    documents: BTreeSet<String>,
    relinked: BTreeSet<String>,
    gone: BTreeSet<String>,
    since: String,
}

impl Touched {
    /// The ref the diff was taken against — `since..HEAD` is the range
    /// whose commits the diff's changes arrived in.
    pub fn since(&self) -> &str {
        &self.since
    }

    /// The document's own record moved ([`GraphDiff::changed_ids`]), or what
    /// its text names did ([`GraphDiff::referrers`]).
    pub fn document(&self, id: &str) -> bool {
        self.documents.contains(id)
    }

    /// Another document names it that did not, or no longer does, or the
    /// last file `[citations]` reads stopped citing it or the first began to.
    /// The record that moved is not this document's; what changed for it is
    /// who points at it.
    pub fn relinked(&self, id: &str) -> bool {
        self.relinked.contains(id)
    }

    /// What stood at `path` was removed: a file there or, where the path may
    /// name a directory, one below it, or a link it was reached through. The
    /// graph has a record of neither a path a document `covers` nor a file
    /// outside the scope one links to, so no other question reaches them.
    pub fn removed(&self, path: &str, names_directory: bool) -> bool {
        Path::new(path)
            .ancestors()
            .any(|at| self.gone.contains(&crate::path_guard::forward_string(at)))
            || names_directory
                && self
                    .gone
                    .range(format!("{path}/")..)
                    .next()
                    .is_some_and(|gone| gone.starts_with(&format!("{path}/")))
    }
}

/// Compute a deterministic structural diff. Every output collection is
/// sorted so two runs on the same inputs produce byte-identical JSON.
pub fn compute_diff(before: &Graph, after: &Graph) -> GraphDiff {
    let before_ids: BTreeSet<&str> = before.nodes().keys().map(String::as_str).collect();
    let after_ids: BTreeSet<&str> = after.nodes().keys().map(String::as_str).collect();

    let added: Vec<NodeRef> = after_ids
        .difference(&before_ids)
        .filter_map(|id| after.node(id))
        .map(NodeRef::from_node)
        .collect();
    let removed: Vec<NodeRef> = before_ids
        .difference(&after_ids)
        .filter_map(|id| before.node(id))
        .map(NodeRef::from_node)
        .collect();

    // Index each graph's edges by `EdgeKey` so the set-difference
    // operates on stable identity (source × target × relation, with
    // unresolved targets keyed on the raw user string) while the
    // output still recovers the full original [`Edge`] — including
    // the `Unresolved::cause` diagnostic. Keying on `EdgeKey` and
    // looking up via the map is a single seam where dedup semantics
    // (collapse `(source, raw, relation)` regardless of resolver
    // cause) and output semantics (preserve the cause for the
    // caller) are reconciled.
    let before_edges = edge_index(before);
    let after_edges = edge_index(after);
    let before_keys: BTreeSet<&EdgeKey> = before_edges.keys().collect();
    let after_keys: BTreeSet<&EdgeKey> = after_edges.keys().collect();

    let added_edges: Vec<EdgeRef> = after_keys
        .difference(&before_keys)
        .filter_map(|k| after_edges.get(*k))
        .map(|e| edge_ref_from(e))
        .collect();
    let removed_edges: Vec<EdgeRef> = before_keys
        .difference(&after_keys)
        .filter_map(|k| before_edges.get(*k))
        .map(|e| edge_ref_from(e))
        .collect();

    // Per-node field changes — only for ids present in both snapshots.
    // Body changes share the same intersection: the whole-body hash
    // changing on a node that exists in both snapshots is what
    // `body_immutable` reacts to.
    let mut transitions = Vec::new();
    let mut field_changes = Vec::new();
    let mut path_changes = Vec::new();
    let mut body_changes = Vec::new();
    for id in before_ids.intersection(&after_ids) {
        let (Some(b), Some(a)) = (before.node(id), after.node(id)) else {
            continue;
        };
        if b.status.as_str() != a.status.as_str() {
            transitions.push(StatusTransition {
                id: (*id).to_string(),
                from: b.status.as_str().to_string(),
                to: a.status.as_str().to_string(),
            });
        }
        collect_field_changes(b, a, &mut field_changes);
        if b.path != a.path {
            path_changes.push(PathChange {
                id: (*id).to_string(),
                from: crate::path_guard::forward_string(&b.path),
                to: crate::path_guard::forward_string(&a.path),
            });
        }
        if b.body_hash != a.body_hash {
            body_changes.push(BodyChange {
                id: (*id).to_string(),
                before_hash: b.body_hash.clone(),
                after_hash: a.body_hash.clone(),
                before_lines_hash: b.body_lines_hash.clone(),
                after_lines_hash: a.body_lines_hash.clone(),
            });
        }
    }

    let (named_before, named_after) = (mention_index(before), mention_index(after));
    let (referrers, renamed): (Vec<&str>, Vec<Option<&str>>) = named_before
        .symmetric_difference(&named_after)
        .map(|named| (named.by, named.of))
        .unzip();
    let recited: Vec<&str> = match (before.citations(), after.citations()) {
        (Some(_), Some(_)) => before_ids
            .intersection(&after_ids)
            .filter(|id| {
                let cited =
                    |graph: &Graph| graph.node(id).map(|node| graph.cited_from_outside(node));
                cited(before) != cited(after)
            })
            .copied()
            .collect(),
        _ => Vec::new(),
    };
    let relinked = renamed.into_iter().flatten().chain(recited);

    field_changes.sort_by(|x, y| x.id.cmp(&y.id).then_with(|| x.field.cmp(&y.field)));
    path_changes.sort_by(|x, y| x.id.cmp(&y.id));
    body_changes.sort_by(|x, y| x.id.cmp(&y.id));

    GraphDiff {
        added_nodes: added,
        removed_nodes: removed,
        added_edges,
        removed_edges,
        status_transitions: transitions,
        field_changes,
        path_changes,
        body_changes,
        referrers: referrers.into_iter().map(str::to_string).collect(),
        relinked: relinked.map(str::to_string).collect(),
    }
}

// ─── helpers ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct EdgeKey {
    source: String,
    target_kind: u8, // 0=resolved, 1=unresolved
    target_payload: String,
    /// An unresolved edge's cause is part of what it reached: a reference
    /// into a document the build could not graph is not the same reference
    /// once it reaches nothing.
    cause: Option<UnresolvedCause>,
    relation: String,
}

impl EdgeKey {
    fn from_edge(e: &Edge) -> Self {
        let (target_kind, target_payload, cause) = match &e.target {
            ResolvedTarget::Resolved { id } => (0u8, id.clone(), None),
            ResolvedTarget::Unresolved { raw, cause } => (1u8, raw.clone(), Some(*cause)),
        };
        Self {
            source: e.source.clone(),
            target_kind,
            target_payload,
            cause,
            relation: e.relation.clone(),
        }
    }
}

/// Map each unique `EdgeKey` to a representative `Edge` from the
/// graph — first encounter wins on dedup, matching the build-time
/// `EdgeIdentity` dedup contract. Returning the original `Edge`
/// rather than a reconstructed view is what lets the diff output
/// preserve the full `ResolvedTarget::Unresolved { raw, cause }`
/// payload through set differencing.
fn edge_index(graph: &Graph) -> BTreeMap<EdgeKey, &Edge> {
    let mut idx = BTreeMap::new();
    for edge in graph.edges() {
        idx.entry(EdgeKey::from_edge(edge)).or_insert(edge);
    }
    idx
}

/// One text naming something: whose it is, what it declares and what it
/// reaches, or the text and the cause where it reaches nothing.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Named<'g> {
    by: &'g str,
    relation: &'g str,
    of: Option<&'g str>,
    unresolved: Option<(&'g str, UnresolvedCause)>,
}

fn mention_index(graph: &Graph) -> BTreeSet<Named<'_>> {
    graph
        .edges()
        .iter()
        .flat_map(|edge| {
            edge.mentions().map(|mention| Named {
                by: mention.by,
                relation: mention.relation,
                of: mention.of,
                unresolved: match &edge.target {
                    ResolvedTarget::Resolved { .. } => None,
                    ResolvedTarget::Unresolved { raw, cause } => Some((raw.as_str(), *cause)),
                },
            })
        })
        .collect()
}

fn edge_ref_from(edge: &Edge) -> EdgeRef {
    EdgeRef {
        source: edge.source.clone(),
        target: edge.target.clone(),
        relation: edge.relation.clone(),
    }
}

/// Serialised `Node` keys that never become a [`FieldChange`]. `id`
/// surfaces as a node add/remove (it is the snapshot join key, so a
/// changed id is a different node), `status` as a [`StatusTransition`]
/// and `path` as a [`PathChange`]; the body fingerprints are reported as
/// a [`BodyChange`]; and `attrs` is expanded per key so callers get the
/// precise field name. Every *other* serialised field is authored
/// frontmatter — so adding a new frontmatter field to [`Node`] is diffed
/// automatically, and the only thing a new *internal* field must do is
/// join this list (guarded by `field_change_field_universe_is_exhaustive`).
const FIELDS_EXCLUDED_FROM_FIELD_CHANGES: &[&str] = &[
    "id",
    "path",
    "status",
    "attrs",
    "frontmatter_relations",
    "body_hash",
    "body_lines_hash",
    "body_start_line",
    "content_hash",
    "parse_issues",
    "inferred_fields",
];

/// Project a node onto its authored frontmatter fields as a JSON map.
/// Derived from `Node`'s own serialisation, so the field set is whatever
/// the model declares minus [`FIELDS_EXCLUDED_FROM_FIELD_CHANGES`] — no hand-kept
/// parallel list to drift. Empty collections / unset options are absent
/// (the model's `skip_serializing_if`), exactly as everywhere else a
/// node serialises.
pub(crate) fn frontmatter_fields(node: &Node) -> serde_json::Map<String, serde_json::Value> {
    let serde_json::Value::Object(mut map) =
        serde_json::to_value(node).expect("Node is JSON-serialisable")
    else {
        unreachable!("Node serialises as a JSON object");
    };
    for field in FIELDS_EXCLUDED_FROM_FIELD_CHANGES {
        map.remove(*field);
    }
    for (field, values) in &node.frontmatter_relations {
        map.insert(field.clone(), serde_json::json!(values));
    }
    for (field, value) in &node.attrs {
        map.insert(field.clone(), value.clone());
    }
    map
}

pub(crate) fn same_frontmatter_fields(
    before: &Node,
    after: &Node,
    selected: impl Fn(&str) -> bool,
) -> bool {
    if selected("status") && before.status != after.status {
        return false;
    }
    let mut changes = Vec::new();
    collect_field_changes(before, after, &mut changes);
    !changes.iter().any(|change| selected(&change.field))
}

fn collect_field_changes(b: &Node, a: &Node, out: &mut Vec<FieldChange>) {
    let id = b.id.as_str();

    let bf = frontmatter_fields(b);
    let af = frontmatter_fields(a);
    let fields: BTreeSet<&str> = bf.keys().chain(af.keys()).map(String::as_str).collect();
    for field in fields {
        let before = bf.get(field);
        let after = af.get(field);
        if before != after {
            out.push(FieldChange {
                id: id.to_string(),
                field: field.to_string(),
                before: before.cloned(),
                after: after.cloned(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Edge, Graph, Kind, ResolvedTarget, Status};
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn n(id: &str, status: &str) -> Node {
        Node {
            id: id.into(),
            path: PathBuf::from(format!("{id}.md")),
            title: id.into(),
            kind: Kind::new("generic"),
            status: Status::new(status),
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

    fn build(nodes: &[Node], edges: Vec<Edge>) -> Graph {
        let map = nodes.iter().map(|n| (n.id.clone(), n.clone())).collect();
        Graph::new(map, edges, vec![], crate::model::GraphMeta::default())
    }

    fn edge(source: &str, target: &str, relation: &str) -> Edge {
        Edge::authored(
            source,
            ResolvedTarget::Resolved { id: target.into() },
            relation,
            "L1",
        )
    }

    #[test]
    fn identity_diff_is_empty() {
        let g = build(&[n("a", "active")], vec![]);
        let d = compute_diff(&g, &g);
        assert!(d.added_nodes.is_empty());
        assert!(d.removed_nodes.is_empty());
        assert!(d.status_transitions.is_empty());
        assert!(d.field_changes.is_empty());
        assert!(d.path_changes.is_empty());
    }

    #[test]
    fn detects_added_and_removed_nodes() {
        let before = build(&[n("a", "active")], vec![]);
        let after = build(&[n("a", "active"), n("b", "active")], vec![]);
        let d = compute_diff(&before, &after);
        assert_eq!(d.added_nodes.len(), 1);
        assert_eq!(d.added_nodes[0].id, "b");
        assert!(d.removed_nodes.is_empty());

        let d_rev = compute_diff(&after, &before);
        assert_eq!(d_rev.removed_nodes.len(), 1);
        assert_eq!(d_rev.removed_nodes[0].id, "b");
    }

    #[test]
    fn detects_status_transition() {
        let before = build(&[n("a", "active")], vec![]);
        let after = build(&[n("a", "archived")], vec![]);
        let d = compute_diff(&before, &after);
        assert_eq!(d.status_transitions.len(), 1);
        let t = &d.status_transitions[0];
        assert_eq!(t.id, "a");
        assert_eq!(t.from, "active");
        assert_eq!(t.to, "archived");
    }

    #[test]
    fn detects_field_change_on_title() {
        let mut before_n = n("a", "active");
        before_n.title = "Old".into();
        let mut after_n = n("a", "active");
        after_n.title = "New".into();
        let d = compute_diff(&build(&[before_n], vec![]), &build(&[after_n], vec![]));
        let titles: Vec<&str> = d
            .field_changes
            .iter()
            .filter(|c| c.field == "title")
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(titles, vec!["a"]);
    }

    /// A move that keeps the id is a change to the record — every
    /// path-keyed reading of the document moved with it — so the diff
    /// names it and `changed_ids` carries it, or a `filename_pattern`
    /// finding a move creates would be the one `--since` never shows.
    #[test]
    fn detects_a_move_that_keeps_the_id() {
        let before_n = n("a", "active");
        let mut after_n = n("a", "active");
        after_n.path = PathBuf::from("docs/moved/a.md");
        let d = compute_diff(&build(&[before_n], vec![]), &build(&[after_n], vec![]));
        assert_eq!(d.path_changes.len(), 1);
        assert_eq!(d.path_changes[0].id, "a");
        assert_eq!(d.path_changes[0].from, "a.md");
        assert_eq!(d.path_changes[0].to, "docs/moved/a.md");
        assert!(
            d.field_changes.is_empty(),
            "a path is not an authored field"
        );
        assert!(d.changed_ids().contains("a"));
    }

    #[test]
    fn detects_added_and_removed_edges() {
        let before = build(
            &[n("a", "active"), n("b", "active")],
            vec![edge("a", "b", "references")],
        );
        let after = build(
            &[n("a", "active"), n("b", "active")],
            vec![edge("a", "b", "related")],
        );
        let d = compute_diff(&before, &after);
        assert_eq!(d.added_edges.len(), 1);
        assert_eq!(d.added_edges[0].relation, "related");
        assert_eq!(d.removed_edges.len(), 1);
        assert_eq!(d.removed_edges[0].relation, "references");
    }

    #[test]
    fn diff_preserves_unresolved_cause_through_round_trip() {
        // Regression gate for the dedup-vs-output reconciliation: the
        // diff keys edges on `(source, raw, relation)` to collapse the
        // same logical reference regardless of resolver cause, but
        // the output must still carry the original `Unresolved.cause`
        // so the caller knows *why* the edge failed to resolve.
        let unresolved_edge = |source: &str, raw: &str, cause: crate::model::UnresolvedCause| {
            Edge::authored(
                source,
                ResolvedTarget::Unresolved {
                    raw: raw.into(),
                    cause,
                },
                "references",
                "L1",
            )
        };

        // `before` has no edges; `after` introduces an unresolved one
        // with a meaningful cause. The added edge in the diff must
        // carry that cause verbatim — not a placeholder.
        let before = build(&[n("a", "active")], vec![]);
        let after = build(
            &[n("a", "active")],
            vec![unresolved_edge(
                "a",
                "missing.md",
                crate::model::UnresolvedCause::EscapesSource,
            )],
        );
        let d = compute_diff(&before, &after);
        assert_eq!(d.added_edges.len(), 1);
        match &d.added_edges[0].target {
            ResolvedTarget::Unresolved { raw, cause } => {
                assert_eq!(raw, "missing.md");
                assert_eq!(
                    *cause,
                    crate::model::UnresolvedCause::EscapesSource,
                    "unresolved cause must survive the EdgeKey round-trip"
                );
            }
            other => panic!("expected unresolved target, got {other:?}"),
        }
    }

    // ─── body_changes ──────────────────────────────────────────────────
    //
    // `body_immutable` consumes `body_changes` directly; the diff must
    // produce one entry per node whose body fingerprint changed, never
    // for added / removed nodes (those are captured by the node-level
    // sets), and the entry must carry both whole-body and per-line
    // hashes so frozen / append-only modes can dispatch without
    // re-reading files.

    fn n_with_body(id: &str, body_hash: &str, lines: &[&str]) -> Node {
        let mut node = n(id, "active");
        node.body_hash = body_hash.to_string();
        node.body_lines_hash = lines.iter().map(|s| s.to_string()).collect();
        node
    }

    #[test]
    fn body_change_emitted_when_whole_body_hash_differs() {
        let before = build(&[n_with_body("a", "h-old", &["l1-old"])], vec![]);
        let after = build(&[n_with_body("a", "h-new", &["l1-new"])], vec![]);
        let d = compute_diff(&before, &after);
        assert_eq!(d.body_changes.len(), 1);
        let c = &d.body_changes[0];
        assert_eq!(c.id, "a");
        assert_eq!(c.before_hash, "h-old");
        assert_eq!(c.after_hash, "h-new");
        assert_eq!(c.before_lines_hash, vec!["l1-old"]);
        assert_eq!(c.after_lines_hash, vec!["l1-new"]);
    }

    #[test]
    fn body_change_omitted_when_hash_unchanged() {
        // Identical fingerprint → no entry. Other fields can still
        // change without inflating `body_changes`.
        let same = build(&[n_with_body("a", "h", &["l1"])], vec![]);
        let d = compute_diff(&same, &same);
        assert!(
            d.body_changes.is_empty(),
            "identical body must not emit a BodyChange entry"
        );
    }

    #[test]
    fn body_change_skips_added_and_removed_nodes() {
        // A node that appears only in `after` is captured by
        // `added_nodes`; it must not also appear in `body_changes`,
        // which would double-count and confuse downstream rules.
        let before = build(&[], vec![]);
        let after = build(&[n_with_body("a", "h", &["l1"])], vec![]);
        let d = compute_diff(&before, &after);
        assert_eq!(d.added_nodes.len(), 1);
        assert!(
            d.body_changes.is_empty(),
            "new node must not appear in body_changes"
        );
    }

    // ─── field-change completeness ─────────────────────────────────────
    //
    // `collect_field_changes` derives the diffable field set from
    // `Node`'s own serialisation minus `FIELDS_EXCLUDED_FROM_FIELD_CHANGES`, so a new
    // *frontmatter* field is diffed automatically. The only way to get it
    // wrong is to add an *internal* field and forget to exclude it. This
    // test fails the instant any `Node` field is added without being
    // classified — frontmatter (diffed) or internal (excluded).

    #[test]
    fn field_change_field_universe_is_exhaustive() {
        let date = jiff::civil::date(2026, 1, 1);
        let full = Node {
            id: "x".into(),
            path: PathBuf::from("docs/x.md"),
            title: "t".into(),
            kind: Kind::new("adr"),
            status: Status::new("active"),
            created: Some(date),
            updated: Some(date),
            reviewed: Some(date),
            owner: Some("o".into()),
            supersedes: vec!["a".into()],
            superseded_by: Some("b".into()),
            implements: vec!["c".into()],
            related: vec!["d".into()],
            tags: vec!["e".into()],
            covers: vec!["f".into()],
            orphan_ok: true,
            attrs: BTreeMap::from([("priority".to_string(), serde_json::json!("high"))]),
            frontmatter_relations: BTreeMap::from([("sources".into(), vec!["a".into()])]),
            body_hash: "h".into(),
            body_lines_hash: vec!["l".into()],
            body_start_line: 1,
            content_hash: "c".into(),
            parse_issues: vec![crate::model::FieldParseIssue {
                field: "created".into(),
                expected: "date (YYYY-MM-DD)".into(),
                found: "string \"x\"".into(),
            }],
            inferred_fields: vec!["status".into()],
        };

        let serde_json::Value::Object(map) = serde_json::to_value(&full).unwrap() else {
            panic!("Node serialises as an object");
        };
        let serialised: BTreeSet<&str> = map.keys().map(String::as_str).collect();

        // The authored frontmatter fields the diff is expected to surface.
        let expected_frontmatter: BTreeSet<&str> = [
            "title",
            "kind",
            "created",
            "updated",
            "reviewed",
            "owner",
            "supersedes",
            "superseded_by",
            "implements",
            "related",
            "tags",
            "covers",
            "orphan_ok",
        ]
        .into_iter()
        .collect();
        let internal: BTreeSet<&str> = FIELDS_EXCLUDED_FROM_FIELD_CHANGES.iter().copied().collect();

        // Every serialised field must be classified as exactly one of the
        // two — no overlap, nothing left over.
        assert!(
            expected_frontmatter.is_disjoint(&internal),
            "a field cannot be both frontmatter and internal"
        );
        let classified: BTreeSet<&str> = expected_frontmatter.union(&internal).copied().collect();
        assert_eq!(
            serialised, classified,
            "every serialised Node field must be classified frontmatter-vs-internal; \
             a new field here means updating expected_frontmatter or FIELDS_EXCLUDED_FROM_FIELD_CHANGES"
        );

        // And the projection used by the diff must be exactly the
        // frontmatter set — not leaking an internal field.
        let projection = frontmatter_fields(&full);
        let projected: BTreeSet<&str> = projection.keys().map(String::as_str).collect();
        let mut expected_projection = expected_frontmatter;
        expected_projection.extend(["priority", "sources"]);
        assert_eq!(
            projected, expected_projection,
            "frontmatter_fields must project exactly the authored frontmatter set"
        );
    }
}
