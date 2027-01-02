use indexmap::IndexMap;
use schemars::JsonSchema;
use serde::ser::SerializeStruct;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

use super::edge::{Edge, Mention};
use super::node::Node;
use crate::citations::{Citation, Citations};

/// An in-scope document that failed to parse and has no node —
/// first-class graph data, so `build` reports it structurally and the
/// node-less `parse_failure` check rule fires from it. `path` is the
/// forward-slash project-root-relative path; `message` carries the
/// full error chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParseFailure {
    pub path: String,
    pub message: String,
    /// SHA-256 of the exact bytes the failed parse consumed (the same
    /// digest the build cache keys on), so a snapshot consumer can
    /// distinguish "same broken bytes" from "changed since build".
    /// When the build could not read the file at all (hard I/O
    /// failure) there are no bytes to hash and this is the empty
    /// string — a sentinel no real digest equals, so the status
    /// content probe can never confirm `current` for an unreadable
    /// file: its state stays unconfirmable until a build can read it.
    pub content_hash: String,
}

/// Build provenance recorded in `graph.json`: the binary version that
/// produced the snapshot and the hash of the graph-shaping config
/// surface (`builder::graph_config_hash`). The snapshot self-describes
/// — staleness probes need no oracle outside the file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GraphMeta {
    pub nodex_version: String,
    pub config_hash: String,
}

/// Immutable document graph with pre-built path and adjacency indices.
/// Indices are derived state — rebuilt by [`Graph::new`] and by the
/// `Deserialize` impl.
#[derive(Clone)]
pub struct Graph {
    nodes: IndexMap<String, Node>,
    edges: Vec<Edge>,
    parse_failures: Vec<ParseFailure>,
    meta: GraphMeta,
    /// The position in `nodes` of the document at each forward-slash path.
    by_path: HashMap<String, usize>,
    /// The other names links give the documents, each with the path in use.
    aliases: BTreeMap<String, String>,
    incoming: BTreeMap<String, Vec<usize>>,
    outgoing: BTreeMap<String, Vec<usize>>,
    citations: Option<Citations>,
    cited: BTreeMap<String, Vec<usize>>,
}

impl Graph {
    /// Construct from canonical parts, deriving the indices.
    pub fn new(
        nodes: IndexMap<String, Node>,
        edges: Vec<Edge>,
        parse_failures: Vec<ParseFailure>,
        meta: GraphMeta,
    ) -> Self {
        let (incoming, outgoing) = build_edge_indices(&edges);
        let by_path = (nodes.values().enumerate())
            .map(|(position, node)| (crate::path_guard::forward_string(&node.path), position))
            .collect();
        Self {
            nodes,
            edges,
            parse_failures,
            meta,
            by_path,
            aliases: BTreeMap::new(),
            incoming,
            outgoing,
            citations: None,
            cited: BTreeMap::new(),
        }
    }

    /// This graph, knowing the other names of its documents.
    pub(crate) fn with_aliases(mut self, aliases: &[crate::builder::AliasedPath]) -> Self {
        self.aliases = (aliases.iter())
            .map(|alias| (alias.path.clone(), alias.named.clone()))
            .collect();
        self
    }

    /// The other names links give the documents, each with the path in use.
    pub(crate) fn aliases(&self) -> &BTreeMap<String, String> {
        &self.aliases
    }

    /// The document `path` names, by whichever of its names.
    pub fn document_named(&self, path: &std::path::Path) -> Option<&Node> {
        let named = self.aliases.get(&crate::path_guard::forward_string(path));
        self.node_by_path(named.map_or(path, std::path::Path::new))
    }

    /// This graph, knowing what cites its documents.
    pub(crate) fn with_citations(mut self, citations: Citations) -> Self {
        self.cited = citations.by_document(&self);
        self.citations = Some(citations);
        self
    }

    /// What is cited without being referred to, where a file was read for it.
    /// Not part of `graph.json`, which answers for the documents and their
    /// edges alone.
    pub fn citations(&self) -> Option<&Citations> {
        self.citations.as_ref()
    }

    /// Where `id` is cited without being referred to, in path and line order:
    /// `None` where no file was read for citations.
    pub fn citations_of(&self, id: &str) -> Option<Vec<&Citation>> {
        let citations = self.citations.as_ref()?;
        Some(
            self.cited
                .get(id)
                .into_iter()
                .flatten()
                .map(|&position| &citations.sites[position])
                .collect(),
        )
    }

    /// Whether a file other than `node`'s own cites it. A citation in the
    /// document's own text is no attention from outside.
    pub(crate) fn cited_from_outside(&self, node: &Node) -> bool {
        (self.citations_of(&node.id).iter().flatten())
            .any(|citation| std::path::Path::new(&citation.path) != node.path)
    }

    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.get(id)
    }

    /// Borrow the node with the given id, or return
    /// [`crate::error::Error::MissingNode`] when it doesn't exist.
    /// Use this at the boundary between user input and graph
    /// operations so a typo surfaces with a typed error rather than
    /// as a silently-empty result.
    pub fn require_node(&self, id: &str) -> crate::error::Result<&Node> {
        self.node(id)
            .ok_or_else(|| crate::error::Error::MissingNode {
                asked: crate::error::Lookup::Id(id.to_string()),
                corpus: self.corpus_without(id),
            })
    }

    /// [`Self::corpus`], for an id it does not hold.
    fn corpus_without(&self, id: &str) -> crate::error::Corpus {
        use crate::error::Corpus;
        let at = |path: &str| {
            let path = crate::path_guard::normalize_relative(std::path::Path::new(path))?;
            self.node_by_path(std::path::Path::new(&path))
        };
        let at_path = at(id).or_else(|| at(&crate::path_guard::composed(id)?));
        match (at_path, self.corpus()) {
            (Some(node), _) => Corpus::PathOf(node.id.clone()),
            (None, Corpus::Documents) if !self.parse_failures.is_empty() => {
                Corpus::Unparsed(self.parse_failures.iter().map(|f| f.path.clone()).collect())
            }
            (None, corpus) => corpus,
        }
    }

    /// What this graph held, for a lookup that missed it. Derived here because
    /// the graph is what a lookup was made against: a miss over no nodes at
    /// all is not a fact about the id, and the remedy that clears it is not a
    /// corrected one.
    pub fn corpus(&self) -> crate::error::Corpus {
        if !self.nodes.is_empty() {
            crate::error::Corpus::Documents
        } else if self.parse_failures.is_empty() {
            crate::error::Corpus::Empty
        } else {
            crate::error::Corpus::OnlyParseFailures
        }
    }

    /// Reverse lookup: find the node whose on-disk path matches.
    /// Path comparison is forward-slash-normalised on both sides; the
    /// caller is expected to have pre-normalised user input (e.g. via
    /// `path_guard::normalize_for_lookup`) to handle `./` prefixes
    /// and absolute paths. Returns `None` for any path not in the
    /// scanned set — including paths excluded by `[scope]`.
    pub fn node_by_path(&self, path: &std::path::Path) -> Option<&Node> {
        let position = self.by_path.get(&crate::path_guard::forward_string(path))?;
        self.nodes.get_index(*position).map(|(_, node)| node)
    }

    /// Every file the build took for a document, with the id of the one it
    /// became: a file that did not parse is there under its name all the same.
    pub(crate) fn files(&self) -> impl Iterator<Item = (Option<&str>, &std::path::Path)> {
        self.nodes
            .values()
            .map(|node| (Some(node.id.as_str()), node.path.as_path()))
            .chain(
                self.parse_failures
                    .iter()
                    .map(|failure| (None, std::path::Path::new(&failure.path))),
            )
    }

    /// Like [`Self::document_named`] but returns a typed
    /// [`crate::error::Error::MissingNode`] for the not-found case —
    /// symmetric with [`Self::require_node`]. CLI handlers consume
    /// this to surface a single canonical error shape regardless of
    /// which lookup key the user supplied.
    pub fn require_node_named(&self, path: &std::path::Path) -> crate::error::Result<&Node> {
        self.document_named(path)
            .ok_or_else(|| crate::error::Error::MissingNode {
                asked: crate::error::Lookup::Path(path.to_path_buf()),
                corpus: {
                    let asked = crate::path_guard::forward_string(path);
                    match self.parse_failures.iter().find(|f| f.path == asked) {
                        Some(failure) => {
                            crate::error::Corpus::AskedUnparsed(failure.message.clone())
                        }
                        None => self.corpus(),
                    }
                },
            })
    }

    pub fn nodes(&self) -> &IndexMap<String, Node> {
        &self.nodes
    }

    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }

    /// Edge indices where `target == id`.
    pub fn incoming_indices(&self, id: &str) -> &[usize] {
        self.incoming
            .get(id)
            .map(|v| v.as_slice())
            .unwrap_or_default()
    }

    fn outgoing_indices(&self, id: &str) -> &[usize] {
        self.outgoing
            .get(id)
            .map(|v| v.as_slice())
            .unwrap_or_default()
    }

    /// Edges pointing to `id`, a self-loop among them. They run the way
    /// their relation does; who wrote `id` down is [`Self::mentions_of`].
    pub fn incoming_edges(&self, id: &str) -> Vec<&Edge> {
        self.incoming_indices(id)
            .iter()
            .filter_map(|&idx| self.edges.get(idx))
            .collect()
    }

    /// The other documents naming `id` in text of their own, by document and
    /// relation: who links here, who a change to it reaches and whether
    /// anything leads to it are all this one question. A document naming
    /// itself is left out, since nothing outside it does.
    pub fn mentions_of(&self, id: &str) -> Vec<Mention<'_>> {
        let mut mentions: Vec<Mention<'_>> = self
            .incoming_edges(id)
            .into_iter()
            .chain(self.outgoing_edges(id))
            .flat_map(Edge::mentions)
            .filter(|mention| mention.of == Some(id) && mention.by != id)
            .collect();
        mentions.sort_by(|a, b| (a.by, a.relation).cmp(&(b.by, b.relation)));
        mentions
    }

    /// Edges originating from `id`.
    pub fn outgoing_edges(&self, id: &str) -> Vec<&Edge> {
        self.outgoing_indices(id)
            .iter()
            .filter_map(|&idx| self.edges.get(idx))
            .collect()
    }

    /// In-scope documents that failed to parse and have no node.
    /// Sorted by path for deterministic output. Consumed by the
    /// node-less `parse_failure` check rule and surfaced structurally
    /// on the build result.
    pub fn parse_failures(&self) -> &[ParseFailure] {
        &self.parse_failures
    }

    /// Build provenance recorded with the snapshot.
    pub fn meta(&self) -> &GraphMeta {
        &self.meta
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }
}

fn build_edge_indices(
    edges: &[Edge],
) -> (BTreeMap<String, Vec<usize>>, BTreeMap<String, Vec<usize>>) {
    let mut incoming: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut outgoing: BTreeMap<String, Vec<usize>> = BTreeMap::new();

    for (idx, edge) in edges.iter().enumerate() {
        outgoing.entry(edge.source.clone()).or_default().push(idx);
        if let Some(target_id) = edge.target.id() {
            incoming.entry(target_id.to_string()).or_default().push(idx);
        }
    }

    (incoming, outgoing)
}

/// Serialised schema revision. Every breaking change to the on-disk
/// shape of `graph.json` bumps this; readers refuse any file whose
/// recorded version does not equal `SCHEMA_VERSION`, with
/// `nodex build` as the escape hatch.
pub const SCHEMA_VERSION: u32 = 18;

/// Serialise meta + nodes + edges + parse failures with a schema-version envelope. Indices are derived
/// state and intentionally omitted.
impl Serialize for Graph {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("Graph", 5)?;
        s.serialize_field("schema_version", &SCHEMA_VERSION)?;
        s.serialize_field("meta", &self.meta)?;
        s.serialize_field("nodes", &self.nodes)?;
        s.serialize_field("edges", &self.edges)?;
        s.serialize_field("parse_failures", &self.parse_failures)?;
        s.end()
    }
}

impl<'de> Deserialize<'de> for Graph {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            schema_version: u32,
            #[serde(default)]
            meta: GraphMeta,
            nodes: IndexMap<String, Node>,
            edges: Vec<Edge>,
            #[serde(default)]
            parse_failures: Vec<ParseFailure>,
        }

        let raw = Raw::deserialize(deserializer)?;
        if raw.schema_version != SCHEMA_VERSION {
            return Err(serde::de::Error::custom(format!(
                "graph.json schema_version {} does not match this binary ({}); \
                 run `nodex build` to regenerate",
                raw.schema_version, SCHEMA_VERSION
            )));
        }
        // The `nodes` map is keyed by id; every lookup and traversal
        // trusts key == `node.id`. A hand-edited or merge-mangled
        // `graph.json` where they differ would make a node findable by key
        // yet dereference a missing entry on its own-id traversal — a
        // panic on user data. Reject it as a parse error so every consumer
        // keeps the invariant for free.
        if let Some((key, node)) = raw.nodes.iter().find(|(key, node)| *key != &node.id) {
            return Err(serde::de::Error::custom(format!(
                "graph.json node keyed {key:?} carries id {:?}; the map key must equal the \
                 node id — regenerate with `nodex build`",
                node.id
            )));
        }
        Ok(Graph::new(
            raw.nodes,
            raw.edges,
            raw.parse_failures,
            raw.meta,
        ))
    }
}

impl std::fmt::Debug for Graph {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Graph")
            .field("nodes", &self.nodes.len())
            .field("edges", &self.edges.len())
            .field("parse_failures", &self.parse_failures.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserialize_rejects_outdated_schema_version() {
        let raw = format!(
            r#"{{"schema_version": {}, "nodes": {{}}, "edges": []}}"#,
            SCHEMA_VERSION - 1
        );
        let err = serde_json::from_str::<Graph>(&raw).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("schema_version"),
            "error must mention schema_version: {msg}"
        );
        assert!(
            msg.contains("nodex build"),
            "error must hint at the regeneration command: {msg}"
        );
    }

    #[test]
    fn deserialize_rejects_node_keyed_under_a_mismatched_id() {
        // A `graph.json` whose `nodes` map key differs from the embedded
        // `node.id` would be findable by key but panic on its own-id
        // traversal. Reject it as a parse error, not a panic on user data.
        let raw = format!(
            r#"{{"schema_version": {SCHEMA_VERSION}, "nodes": {{"a": {{"id": "b", "path": "a.md", "title": "A", "kind": "generic", "status": "active", "body_start_line": 1}}}}, "edges": []}}"#
        );
        let err = serde_json::from_str::<Graph>(&raw).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("keyed") && msg.contains("\"a\"") && msg.contains("\"b\""),
            "error must name the mismatched key and id: {msg}"
        );
    }

    #[test]
    fn meta_and_parse_failures_round_trip_through_serialisation() {
        // Provenance and recorded drops are canonical graph data: a
        // serialise → deserialise cycle must preserve both byte-for-byte
        // so snapshot consumers read exactly what the build recorded.
        let graph = Graph::new(
            IndexMap::new(),
            vec![],
            vec![ParseFailure {
                path: "docs/bad.md".into(),
                message: "parse error at docs/bad.md: yaml: …".into(),
                content_hash: "abc123".into(),
            }],
            GraphMeta {
                nodex_version: "0.15.0".into(),
                config_hash: "deadbeef".into(),
            },
        );
        let json = serde_json::to_string(&graph).unwrap();
        let back: Graph = serde_json::from_str(&json).unwrap();
        assert_eq!(back.meta().nodex_version, "0.15.0");
        assert_eq!(back.meta().config_hash, "deadbeef");
        assert_eq!(back.parse_failures(), graph.parse_failures());
    }
}
