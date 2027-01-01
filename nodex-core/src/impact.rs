//! Impact analysis: which documents depend on what a diff changed.
//!
//! A *modified* document is paired with what depends on it, a *removed* one
//! with the documents whose text still names it, and a *moved* one with both.
//! What a change broke is asked of the rules that judge references
//! ([`crate::rules::broken_references`]), a file outside the graph among it.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::Serialize;

use crate::diff::{EdgeRef, GraphDiff};
use crate::model::{Graph, ResolvedTarget};
use crate::query::NodeRef;
use crate::query::dependents::{DependentEntry, find_dependents};
use crate::rules::Violation;

/// How a document changed between the two snapshots, as far as impact goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// Present before, gone after.
    Removed,
    /// Present in both under a different path, with its id kept. A relative
    /// reference resolves by path, so a move reaches the dependents an edit
    /// does.
    Moved,
    /// Status, a frontmatter field, or the body changed in place.
    Modified,
}

/// One changed document paired with the documents that depend on it.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ImpactEntry {
    pub id: String,
    pub change: ChangeKind,
    /// The documents that depend on it after the change, within the requested
    /// hops, then those whose text named it before, still does and no longer
    /// reaches it, with what depends on them. A document in both is listed
    /// once, under the reference that still holds; `broken` lists every one
    /// that does not.
    pub dependents: Vec<DependentEntry>,
}

/// What a change did, whom it reaches and what it broke.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ImpactReport {
    /// The commit the change starts at: where the two refs parted, which is
    /// the earlier ref's own commit where the later one holds it.
    pub before: String,
    /// The commit that made it.
    pub after: String,
    pub diff: GraphDiff,
    /// Per changed document with at least one dependent. An added one had
    /// none before; a change that reaches nobody is in `diff` alone.
    pub impacted: Vec<ImpactEntry>,
    /// Every reference that is broken after the change and was not before, as
    /// `check` reports it: a document's link or relation, a `covers` path and
    /// a citation in a file `[citations]` reads. A reference an `info` policy
    /// row claims is not one.
    pub broken: Vec<Violation>,
}

/// Pair each document `diff` changed with those that depend on it.
///
/// `relations` restricts which relations are followed (empty = every one), and
/// `max_depth` how far a dependent of a dependent is.
pub fn find_impacted(
    before: &Graph,
    after: &Graph,
    diff: &GraphDiff,
    relations: &[String],
    max_depth: u32,
) -> Vec<ImpactEntry> {
    let added: BTreeSet<&str> = diff.added_nodes.iter().map(|n| n.id.as_str()).collect();
    let moved: BTreeSet<&str> = diff.path_changes.iter().map(|c| c.id.as_str()).collect();
    diff.changed_ids()
        .into_iter()
        .filter(|id| !added.contains(id))
        .filter_map(|id| {
            let standing = find_dependents(after, id, Some(max_depth), relations);
            let change = match (&standing, moved.contains(id)) {
                (Err(_), _) => ChangeKind::Removed,
                (Ok(_), true) => ChangeKind::Moved,
                (Ok(_), false) => ChangeKind::Modified,
            };
            let mut listed: BTreeSet<String> = BTreeSet::new();
            let dependents: Vec<DependentEntry> = standing
                .map(|report| report.dependents)
                .unwrap_or_default()
                .into_iter()
                .chain(stranded(before, after, id, relations, max_depth))
                .filter(|dependent| listed.insert(dependent.node.id.clone()))
                .collect();
            (!dependents.is_empty()).then(|| ImpactEntry {
                id: id.to_string(),
                change,
                dependents,
            })
        })
        .collect()
}

/// The documents whose text named `id` in `before` and, left as it was written,
/// reaches nothing in `after`, and those that depend on them within `max_depth`
/// hops of `id`. Nearest first, so a document reached twice is listed by its
/// shortest way.
fn stranded(
    before: &Graph,
    after: &Graph,
    id: &str,
    relations: &[String],
    max_depth: u32,
) -> Vec<DependentEntry> {
    let left: Vec<DependentEntry> = before
        .mentions_of(id)
        .into_iter()
        .filter(|mention| relations.is_empty() || relations.iter().any(|r| r == mention.relation))
        .filter_map(|mention| {
            let referrer = after.node(mention.by)?;
            let edge = after.outgoing_edges(mention.by).into_iter().find(|edge| {
                matches!(edge.target, ResolvedTarget::Unresolved { .. })
                    && edge.relation == mention.relation
                    && edge.references.iter().any(|left| {
                        mention.references.iter().any(|written| {
                            left.syntax == written.syntax && left.target == written.target
                        })
                    })
            })?;
            Some(DependentEntry {
                node: NodeRef::from_node(referrer),
                hops: 1,
                via: vec![EdgeRef {
                    source: edge.source.clone(),
                    target: edge.target.clone(),
                    relation: edge.relation.clone(),
                }],
            })
        })
        .collect();
    let mut reached: Vec<DependentEntry> = left
        .iter()
        .flat_map(|stranded| {
            find_dependents(after, &stranded.node.id, Some(max_depth - 1), relations)
                .map(|report| report.dependents)
                .unwrap_or_default()
                .into_iter()
                .map(|further| DependentEntry {
                    hops: further.hops + stranded.hops,
                    via: [further.via, stranded.via.clone()].concat(),
                    node: further.node,
                })
        })
        .collect();
    reached.sort_by(|a, b| (a.hops, &a.node.id).cmp(&(b.hops, &b.node.id)));
    left.into_iter().chain(reached).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Edge, Kind, Node, ResolvedTarget, Status};
    use indexmap::IndexMap;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn node(id: &str) -> Node {
        Node {
            id: id.into(),
            path: PathBuf::from(format!("docs/{id}.md")),
            title: id.into(),
            kind: Kind::new("generic"),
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

    fn names(source: &str, target: &str) -> Edge {
        Edge::authored(
            source,
            ResolvedTarget::resolved(target),
            "implements",
            "frontmatter:implements",
        )
    }

    fn strands(source: &str, raw: &str) -> Edge {
        Edge::authored(
            source,
            ResolvedTarget::unresolved(raw, crate::model::UnresolvedCause::IdNotFound),
            "implements",
            "frontmatter:implements",
        )
    }

    fn graph(nodes: Vec<Node>, edges: Vec<Edge>) -> Graph {
        let nodes: IndexMap<String, Node> = nodes.into_iter().map(|n| (n.id.clone(), n)).collect();
        Graph::new(nodes, edges, vec![], crate::model::GraphMeta::default())
    }

    fn impacted(before: &Graph, after: &Graph) -> Vec<(String, ChangeKind, Vec<String>)> {
        let diff = crate::diff::compute_diff(before, after);
        find_impacted(before, after, &diff, &[], u32::MAX)
            .into_iter()
            .map(|entry| {
                let dependents = entry.dependents.into_iter().map(|d| d.node.id).collect();
                (entry.id, entry.change, dependents)
            })
            .collect()
    }

    /// A document left naming what a change removed depends on it; one the
    /// same change repointed does not, and neither does a document only an
    /// added one is named by.
    #[test]
    fn a_removal_reaches_the_documents_still_naming_it() {
        let before = graph(
            vec![node("spec"), node("left"), node("repointed")],
            vec![names("left", "spec"), names("repointed", "spec")],
        );
        let after = graph(
            vec![node("next"), node("left"), node("repointed")],
            vec![strands("left", "spec"), names("repointed", "next")],
        );
        assert_eq!(
            impacted(&before, &after),
            [("spec".into(), ChangeKind::Removed, vec!["left".into()])]
        );
    }

    /// A document linking to one that went is no document the change modified:
    /// what links to it in turn is reached from the one that went, a hop further.
    #[test]
    fn a_document_whose_target_went_is_not_called_modified() {
        let before = graph(
            vec![node("gone"), node("index"), node("top")],
            vec![names("index", "gone"), names("top", "index")],
        );
        let after = graph(
            vec![node("index"), node("top")],
            vec![strands("index", "gone"), names("top", "index")],
        );
        assert_eq!(
            impacted(&before, &after),
            [(
                "gone".into(),
                ChangeKind::Removed,
                vec!["index".into(), "top".into()]
            )]
        );
        let diff = crate::diff::compute_diff(&before, &after);
        let reached = |depth| {
            let gone = &find_impacted(&before, &after, &diff, &[], depth)[0];
            (gone.dependents.iter())
                .map(|one| (one.node.id.clone(), one.hops, one.via.len()))
                .collect::<Vec<_>>()
        };
        assert_eq!(reached(1), [("index".into(), 1, 1)]);
        assert_eq!(reached(2), [("index".into(), 1, 1), ("top".into(), 2, 2)]);
    }

    /// A move keeps what its references followed, and reaches the document
    /// left naming where it was.
    #[test]
    fn a_move_reaches_both_who_followed_it_and_who_did_not() {
        let moved = Node {
            path: PathBuf::from("docs/moved/a.md"),
            ..node("a")
        };
        let before = graph(
            vec![node("a"), node("follows"), node("left")],
            vec![names("follows", "a"), names("left", "a")],
        );
        let after = graph(
            vec![moved, node("follows"), node("left")],
            vec![names("follows", "a"), strands("left", "a")],
        );
        assert_eq!(
            impacted(&before, &after),
            [(
                "a".into(),
                ChangeKind::Moved,
                vec!["follows".into(), "left".into()]
            )]
        );
    }
}
